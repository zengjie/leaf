//! `leaf browser` drawn by the terminal itself.
//!
//! The WebKit helper (src/browser/surface.swift) runs the whole browser, its
//! bar, find bar, composer and dialogs included, in a window off the Mac's
//! screen, and sends pictures of it here. This view draws them into the pane
//! with Kitty graphics (`kitty`) and sends back the mouse, keys and pastes
//! the terminal reports. Because the pane itself holds the browser, it shows
//! wherever the terminal does: in Rex on the Mac, on an iPhone or iPad
//! connected to the same session, or in any other terminal with Kitty
//! graphics. Nothing floats over the terminal, so nothing can drift away
//! from it or disappear when spaces change.
//!
//! The pane is cut into rows of cells, each known by its content (`Rows`),
//! and only rows the terminal doesn't hold yet are sent: typing in a field
//! sends a row, and scrolling sends the rows that come into view while the
//! rest move, which matters most over a phone's connection.
//!
//! Questions about elements picked in the page come from the helper as the
//! overlay's requests do, and are answered by `browser::answer`.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use base64::Engine;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
    MouseButton, MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate, SetTitle};
use crossterm::{execute, queue};
use ratatui::layout::Rect;
use ratatui_image::picker::ProtocolType;
use serde::{Deserialize, Serialize};

use crate::browserkeys::BrowserAction;
use crate::browserlog::{self, BrowserLog};
use crate::keymap::Keymap;
use crate::kitty::{self, Encoded, Kitty};

/// The largest message the helper may send: a frame for a 6K pane.
const MAX_MESSAGE: usize = 8 + 6144 * 3456 * 4;
/// How long the loop waits for input or a frame before it looks anyway.
const IDLE: Duration = Duration::from_millis(100);

#[derive(Debug, thiserror::Error)]
pub enum ViewFailed {
    #[error("this terminal doesn't show Kitty graphics")]
    NoGraphics,
    #[error("couldn't start {what} at {path} ({error})")]
    Start {
        what: &'static str,
        path: String,
        error: io::Error,
    },
    #[error("the terminal stopped responding ({0})")]
    Terminal(#[from] io::Error),
    #[error("{what} stopped ({why}). Run `{reopen}` again to reopen it")]
    HelperStopped {
        what: &'static str,
        reopen: &'static str,
        why: String,
    },
}

// MARK: The helper's protocol

/// Input for the helper, one JSON line on its stdin.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    /// The pane's size in pixels, and device pixels per point.
    Resize { width: u32, height: u32, scale: f64 },
    Mouse {
        action: MouseAction,
        button: Button,
        x: u32,
        y: u32,
        mods: Vec<&'static str>,
    },
    Scroll {
        x: u32,
        y: u32,
        dx: i32,
        dy: i32,
        mods: Vec<&'static str>,
    },
    /// `key` names a key that types no text (`enter`, `left`, `f5`); for
    /// one that does it's empty and `text` holds what it types.
    Key {
        key: String,
        text: String,
        mods: Vec<&'static str>,
    },
    /// Pasted text.
    Text { text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum MouseAction {
    Down,
    Up,
    Drag,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Button {
    Left,
    Right,
    Middle,
}

impl From<MouseButton> for Button {
    fn from(button: MouseButton) -> Self {
        match button {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
        }
    }
}

/// What the helper tells this view, beside the requests `browser::answer`
/// handles.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    /// The page's title, for the terminal's.
    Title { title: String },
    /// What a copy put on the Mac's clipboard, for the person's own.
    Clipboard { text: String },
    /// The person closed the browser (`cmd+w`, the bar's close button).
    Closed {},
}

/// One message from the helper's stdout.
#[derive(Debug, PartialEq)]
enum Message {
    Event(Event),
    /// A request for leaf, as the overlay sends them: a question for the
    /// agent, or which agent that would be.
    Request(String),
    Frame {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
}

/// The requests `browser::answer` handles, by their key.
const REQUESTS: [&str; 3] = ["ask", "agent", "pane_address"];

impl Message {
    /// Reads one message: a kind byte, a little-endian u32 length, the body.
    /// `None` at the end of the stream.
    fn read(from: &mut impl Read) -> io::Result<Option<Message>> {
        loop {
            let mut header = [0u8; 5];
            match from.read_exact(&mut header) {
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                other => other?,
            }
            let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
            if length > MAX_MESSAGE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("a message of {length} bytes, more than a frame can be"),
                ));
            }
            if header[0] == b'F' {
                return Message::read_frame(from, length).map(Some);
            }
            let mut body = vec![0; length];
            from.read_exact(&mut body)?;
            // An event from a newer helper is skipped, not fatal.
            if let Some(message) = Message::decode(header[0], body)? {
                return Ok(Some(message));
            }
        }
    }

    /// Reads a frame's body of `length` bytes: its size, then the pixels,
    /// straight into their own buffer. A frame can be tens of megabytes, and
    /// cutting the size off the front afterwards would move all of it.
    fn read_frame(from: &mut impl Read, length: usize) -> io::Result<Message> {
        let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
        if length < 8 {
            return Err(invalid(format!("a frame of {length} bytes")));
        }
        let mut size = [0u8; 8];
        from.read_exact(&mut size)?;
        let width = u32::from_le_bytes([size[0], size[1], size[2], size[3]]);
        let height = u32::from_le_bytes([size[4], size[5], size[6], size[7]]);
        let expected = width as usize * height as usize * 4;
        if length - 8 != expected {
            return Err(invalid(format!(
                "a {width}×{height} frame with {} bytes of pixels, not {expected}",
                length - 8
            )));
        }
        let mut pixels = vec![0; expected];
        from.read_exact(&mut pixels)?;
        Ok(Message::Frame {
            width,
            height,
            pixels,
        })
    }

    fn decode(kind: u8, body: Vec<u8>) -> io::Result<Option<Message>> {
        let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
        match kind {
            b'J' => {
                let value: serde_json::Value = serde_json::from_slice(&body)
                    .map_err(|e| invalid(format!("an event that isn't JSON ({e})")))?;
                let request = value
                    .as_object()
                    .is_some_and(|object| REQUESTS.iter().any(|key| object.contains_key(*key)));
                if request {
                    return Ok(Some(Message::Request(value.to_string())));
                }
                Ok(serde_json::from_value(value).ok().map(Message::Event))
            }
            other => Err(invalid(format!("a message of unknown kind {other}"))),
        }
    }
}

// MARK: Rows

/// How the pane is cut: its size in cells and a cell's size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Grid {
    cols: u16,
    rows: u16,
    cell: (u16, u16),
    /// Counts the changes of size. The terminal's pictures are let go of at
    /// each one, so a grid that comes back to an earlier size is still a
    /// new one, whose rows all have to be sent again.
    generation: u64,
}

impl Grid {
    /// The frame size, in pixels, that fills the grid exactly.
    fn pixels(self) -> (u32, u32) {
        (
            u32::from(self.cols) * u32::from(self.cell.0),
            u32::from(self.rows) * u32::from(self.cell.1),
        )
    }
}

/// A frame as the helper sends it: BGRA, rows packed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Frame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

/// A row of the pane's pixels, known by their content.
type RowKey = u64;

/// FNV-style hashing a word at a time: fast enough to run over every pixel
/// of every frame, and 64 bits leave collisions out of reach.
fn row_key(pixels: &[u8]) -> RowKey {
    let (words, rest) = pixels.as_chunks::<8>();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for word in words {
        hash = (hash ^ u64::from_le_bytes(*word)).wrapping_mul(0x0100_0000_01b3);
        hash ^= hash >> 29;
    }
    for byte in rest {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// What the screen is to show next.
enum Update {
    /// A frame that doesn't fit the grid, shown whole, stretched over the
    /// pane, while the helper catches up with a new size.
    Whole(Encoded),
    /// The pane row by row, each row named by its content, with pictures
    /// for the rows the terminal doesn't have yet.
    Rows {
        rows: Vec<RowKey>,
        pictures: HashMap<RowKey, Encoded>,
        /// Every row's picture is here: the terminal may have lost the ones
        /// it held (see `AFRESH`), so they all go again.
        afresh: bool,
    },
}

impl Update {
    /// The same rows, marked to replace everything the terminal holds.
    fn afresh(self) -> Update {
        match self {
            Update::Rows { rows, pictures, .. } => Update::Rows {
                rows,
                pictures,
                afresh: true,
            },
            whole => whole,
        }
    }

    /// Folds a newer update into this one, which hasn't been shown yet: the
    /// newer layout wins, and every picture either brings stays, since the
    /// newer one counts on the older one's having arrived.
    fn merge(&mut self, newer: Update) {
        let older = std::mem::replace(self, newer);
        if let (
            Update::Rows {
                pictures: kept,
                afresh: older_afresh,
                ..
            },
            Update::Rows {
                rows,
                pictures,
                afresh,
            },
        ) = (older, self)
        {
            // The newer one counts on the older one's starting over.
            *afresh |= older_afresh;
            // Rows the newest layout doesn't show are of no use; one that
            // comes back later is encoded again.
            for (key, picture) in kept {
                if rows.contains(&key) {
                    pictures.entry(key).or_insert(picture);
                }
            }
        }
    }
}

/// Cuts frames into rows of cells and finds the ones the terminal lacks.
/// A page that scrolls brings back rows it already has, one cell lower or
/// higher, so a scroll costs only the rows that come into view, and a fixed
/// header costs nothing. Every row is sent sharp.
#[derive(Default)]
struct Rows {
    /// The rows of the last frame, which the terminal holds.
    known: HashSet<RowKey>,
    grid: Option<Grid>,
    /// Send moving pictures at half size (see `MOVING`). Off in tests
    /// that count rows.
    halve_moving: bool,
    /// When the last frame was cut, to tell frames that keep coming.
    last: Option<std::time::Instant>,
    /// True when the last update went out at half size: the frame it came
    /// from is cut again, sharp, once frames stop.
    blurred: bool,
    /// The rows of the last frame cut, however it went out, to tell how much
    /// the next one changed.
    previous: HashSet<RowKey>,
}

impl Rows {
    fn update(&mut self, grid: Grid, frame: &Frame) -> Option<Update> {
        self.update_at(grid, frame, std::time::Instant::now())
    }

    fn update_at(&mut self, grid: Grid, frame: &Frame, now: std::time::Instant) -> Option<Update> {
        if grid.cols == 0 || grid.rows == 0 {
            return None;
        }
        let soon = self
            .last
            .is_some_and(|last| now.duration_since(last) < MOVING);
        self.last = Some(now);
        if (frame.width, frame.height) != grid.pixels() {
            self.known.clear();
            self.grid = None;
            return Encoded::bgra(frame.width, frame.height, &frame.pixels).map(Update::Whole);
        }
        if self.grid != Some(grid) {
            self.known.clear();
            self.grid = Some(grid);
        }
        let size = frame.width as usize * 4 * usize::from(grid.cell.1);
        let cut: Vec<&[u8]> = frame.pixels.chunks_exact(size).collect();
        let rows = keys_of(&cut);
        let unseen = rows
            .iter()
            .filter(|key| !self.previous.contains(key))
            .count();
        self.previous = rows.iter().copied().collect();
        // Most of the pane changing, frame after frame: something moves
        // (a phone turning, a page scrolling fast). Half the pixels each
        // way cost a quarter of the time, so many more frames get through;
        // the still picture is sent sharp once the moving stops.
        self.blurred = self.halve_moving && soon && rows.len() >= 4 && unseen * 2 > rows.len();
        if self.blurred {
            // One picture for the whole pane, not one a row: the terminal
            // stretches each picture over its cells, and the edges of
            // stretched rows showed as lines across the pane. Compressed
            // on every core, it still keeps up.
            let (width, height, half) = halved(frame);
            self.known.clear();
            return Encoded::bgra_parallel(width, height, &half).map(Update::Whole);
        }
        Some(self.rows(rows, &cut, frame.width, u32::from(grid.cell.1)))
    }

    /// The update for a frame cut into `cut`, named `keys`: pictures for
    /// the rows the terminal lacks.
    fn rows(&mut self, rows: Vec<RowKey>, cut: &[&[u8]], width: u32, height: u32) -> Update {
        let mut fresh: Vec<(RowKey, &[u8])> = Vec::new();
        for (&key, &pixels) in rows.iter().zip(cut) {
            if !self.known.contains(&key) && !fresh.iter().any(|(seen, _)| *seen == key) {
                fresh.push((key, pixels));
            }
        }
        let pictures = encode_all(&fresh, width, height);
        self.known = rows.iter().copied().collect();
        Update::Rows {
            rows,
            pictures,
            afresh: false,
        }
    }
}

/// How soon a frame must follow the last for the picture to count as
/// moving.
const MOVING: Duration = Duration::from_millis(150);

/// How long the pane stays still before every row is sent once more. The
/// terminal can lose pictures leaf still counts on: in the Herdr app the
/// simulator's bar went blank while the phone below it kept changing, and
/// came back only when the pane was resized. Rows that never change would
/// otherwise never be sent again.
const AFRESH: Duration = Duration::from_secs(1);

/// The longest the pane goes without every row sent once more, for a pane
/// that never stays still for `AFRESH`: a video, a spinner or a blinking
/// caret keeps frames coming, and a lost picture of a row that doesn't
/// change would stay lost.
const AFRESH_ANYWAY: Duration = Duration::from_secs(5);

/// Whether the next frame goes out with every row, `since` after the pane
/// was last sent whole.
fn due_afresh(since: Duration) -> bool {
    since >= AFRESH_ANYWAY
}

/// A frame at half its width and height, each pixel the average of four.
fn halved(frame: &Frame) -> (u32, u32, Vec<u8>) {
    let (width, height) = (frame.width / 2, frame.height / 2);
    let stride = frame.width as usize * 4;
    let mut out = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height as usize {
        let top = &frame.pixels[2 * y * stride..][..stride];
        let bottom = &frame.pixels[(2 * y + 1) * stride..][..stride];
        for x in 0..width as usize {
            for channel in 0..4 {
                let at = 8 * x + channel;
                let sum = u16::from(top[at])
                    + u16::from(top[at + 4])
                    + u16::from(bottom[at])
                    + u16::from(bottom[at + 4]);
                out.push(((sum + 2) / 4) as u8);
            }
        }
    }
    (width, height, out)
}

/// Names rows by their content on every core: one core takes about 5ms
/// for a Retina pane, more than half of a frame at 120 a second.
fn keys_of(rows: &[&[u8]]) -> Vec<RowKey> {
    if rows.is_empty() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(rows.len());
    let per = rows.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let keys = |chunk: &[&[u8]]| chunk.iter().map(|row| row_key(row)).collect::<Vec<_>>();
        let jobs: Vec<_> = rows
            .chunks(per)
            .map(|chunk| (chunk, scope.spawn(move || keys(chunk))))
            .collect();
        // Every row needs its key, in order, so a failed worker's rows are
        // named here instead.
        jobs.into_iter()
            .flat_map(|(chunk, job)| job.join().unwrap_or_else(|_| keys(chunk)))
            .collect()
    })
}

/// Compresses rows on every core: a page's first frame brings them all.
fn encode_all(rows: &[(RowKey, &[u8])], width: u32, height: u32) -> HashMap<RowKey, Encoded> {
    if rows.is_empty() {
        return HashMap::new();
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(rows.len());
    let per = rows.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let jobs: Vec<_> = rows
            .chunks(per)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .filter_map(|(key, pixels)| {
                            Some((*key, Encoded::bgra(width, height, pixels)?))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        jobs.into_iter()
            .filter_map(|job| job.join().ok())
            .flatten()
            .collect()
    })
}

/// What reaches the loop from other threads. Everything comes down one
/// channel, so the loop sleeps until there's something to do and draws a
/// frame the moment it's cut, rather than at the next poll.
enum Incoming {
    /// What the terminal reports: keys, the mouse, pastes and resizes.
    Terminal(TermEvent),
    /// Reading the terminal failed.
    TerminalFailed(io::Error),
    Event(Event),
    Request(String),
    /// An answer to a request, for the helper.
    Reply(String),
    /// A new update is in the slot.
    Frame,
    /// The helper closed its output, with why.
    Gone(String),
}

/// The newest frame not yet cut, and the signal that one arrived.
#[derive(Default)]
struct Latest {
    frame: Mutex<Option<Frame>>,
    arrived: Condvar,
}

/// Reads the helper's messages on a thread of its own, and cuts frames on
/// another. Only the newest frame is ever cut: a slow terminal skips frames
/// rather than falling behind, and updates not yet shown merge in `slot`.
fn read_helper(
    from: impl Read + Send + 'static,
    to: Sender<Incoming>,
    slot: Arc<Mutex<Option<(u64, Update)>>>,
    grid: Arc<Mutex<Grid>>,
    log: BrowserLog,
) {
    let latest = Arc::new(Latest::default());
    let frames = Arc::clone(&latest);
    let wake = to.clone();
    std::thread::spawn(move || cut_frames(&frames, &grid, &slot, &wake));
    std::thread::spawn(move || {
        let mut from = BufReader::with_capacity(1 << 20, from);
        let mut frames: u64 = 0;
        loop {
            let incoming = match Message::read(&mut from) {
                Ok(Some(Message::Event(event))) => Incoming::Event(event),
                Ok(Some(Message::Request(line))) => Incoming::Request(line),
                Ok(Some(Message::Frame {
                    width,
                    height,
                    pixels,
                })) => {
                    frames += 1;
                    if browserlog::worth_logging(frames) {
                        log.line(&format!("frame {frames} from the helper: {width}x{height}"));
                    }
                    if let Ok(mut waiting) = latest.frame.lock() {
                        *waiting = Some(Frame {
                            width,
                            height,
                            pixels,
                        });
                        latest.arrived.notify_one();
                    }
                    continue;
                }
                Ok(None) => Incoming::Gone("it closed its output".into()),
                Err(error) => Incoming::Gone(error.to_string()),
            };
            if let Incoming::Gone(why) = &incoming {
                log.line(&format!("helper output ended after {frames} frames: {why}"));
            }
            let gone = matches!(incoming, Incoming::Gone(_));
            if to.send(incoming).is_err() || gone {
                break;
            }
        }
    });
}

/// Reads the terminal on a thread of its own until `stop` is set.
fn read_terminal(to: Sender<Incoming>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            // A timeout, so a stopped loop is noticed: `read` alone would
            // wait for a key that may never come.
            let incoming = match event::poll(IDLE) {
                Ok(false) => continue,
                Ok(true) => match event::read() {
                    Ok(event) => Incoming::Terminal(event),
                    Err(error) => Incoming::TerminalFailed(error),
                },
                Err(error) => Incoming::TerminalFailed(error),
            };
            let failed = matches!(incoming, Incoming::TerminalFailed(_));
            if to.send(incoming).is_err() || failed {
                break;
            }
        }
    });
}

fn cut_frames(
    latest: &Latest,
    grid: &Mutex<Grid>,
    slot: &Mutex<Option<(u64, Update)>>,
    to: &Sender<Incoming>,
) {
    let mut rows = Rows {
        halve_moving: true,
        ..Rows::default()
    };
    // The last frame cut; whether it went out at half size; and whether the
    // pane has been sent whole again since (see `AFRESH`).
    let mut last: Option<Frame> = None;
    let mut blurred = false;
    let mut refreshed = true;
    // When the terminal last got the whole pane: every row, or one picture
    // over all of it.
    let mut whole_at = std::time::Instant::now();
    loop {
        let frame = {
            let Ok(waiting) = latest.frame.lock() else {
                return;
            };
            // A picture sent at half size waits only until the moving
            // stops; a sharp one until the pane has been still a moment.
            let wait = if blurred {
                MOVING
            } else if !refreshed && last.is_some() {
                AFRESH
            } else {
                Duration::from_secs(3600)
            };
            let Ok((mut waiting, _)) = latest
                .arrived
                .wait_timeout_while(waiting, wait, |frame| frame.is_none())
            else {
                return;
            };
            waiting.take()
        };
        let Ok(grid) = grid.lock().map(|grid| *grid) else {
            return;
        };
        let update = match frame {
            Some(frame) => {
                let afresh = due_afresh(whole_at.elapsed());
                if afresh {
                    rows.known.clear();
                    rows.last = None;
                }
                let update = rows.update(grid, &frame);
                blurred = rows.blurred;
                if afresh || blurred {
                    whole_at = std::time::Instant::now();
                }
                refreshed = false;
                last = Some(frame);
                if afresh {
                    update.map(Update::afresh)
                } else {
                    update
                }
            }
            // Frames stopped: the last one, sharp. Every row goes, as the
            // half-size picture replaced them all.
            None if blurred => {
                blurred = false;
                refreshed = true;
                rows.last = None;
                last.as_ref().and_then(|frame| rows.update(grid, frame))
            }
            // Still for a moment: every row once more.
            None if !refreshed => {
                refreshed = true;
                whole_at = std::time::Instant::now();
                rows.known.clear();
                rows.last = None;
                last.as_ref()
                    .and_then(|frame| rows.update(grid, frame))
                    .map(Update::afresh)
            }
            None => continue,
        };
        let Some(update) = update else {
            continue;
        };
        if let Ok(mut slot) = slot.lock() {
            // An update for an earlier size is of no use any more.
            match slot.as_mut() {
                Some((generation, waiting)) if *generation == grid.generation => {
                    waiting.merge(update)
                }
                _ => *slot = Some((grid.generation, update)),
            }
        }
        if to.send(Incoming::Frame).is_err() {
            return;
        }
    }
}

// MARK: Keys for the page

fn mods(modifiers: KeyModifiers) -> Vec<&'static str> {
    [
        (KeyModifiers::SHIFT, "shift"),
        (KeyModifiers::CONTROL, "ctrl"),
        (KeyModifiers::ALT, "alt"),
        (KeyModifiers::SUPER, "cmd"),
    ]
    .into_iter()
    .filter(|(flag, _)| modifiers.contains(*flag))
    .map(|(_, name)| name)
    .collect()
}

/// The key the browser gets for a key typed in the terminal.
fn page_key(key: &KeyEvent) -> Option<Command> {
    let mut modifiers = key.modifiers;
    let named = |name: &str| (name.to_owned(), String::new());
    let (name, text) = match key.code {
        KeyCode::Char(c) => (String::new(), c.to_string()),
        KeyCode::Enter => named("enter"),
        KeyCode::Tab => named("tab"),
        KeyCode::BackTab => {
            modifiers |= KeyModifiers::SHIFT;
            named("tab")
        }
        KeyCode::Backspace => named("backspace"),
        KeyCode::Esc => named("esc"),
        KeyCode::Left => named("left"),
        KeyCode::Right => named("right"),
        KeyCode::Up => named("up"),
        KeyCode::Down => named("down"),
        KeyCode::Home => named("home"),
        KeyCode::End => named("end"),
        KeyCode::PageUp => named("pageup"),
        KeyCode::PageDown => named("pagedown"),
        KeyCode::Delete => named("delete"),
        KeyCode::Insert => named("insert"),
        KeyCode::F(n @ 1..=12) => (format!("f{n}"), String::new()),
        _ => return None,
    };
    Some(Command::Key {
        key: name,
        text,
        mods: mods(modifiers),
    })
}

/// The browser shortcut an action stands for, as a key for the helper.
fn shortcut(action: BrowserAction) -> Option<Command> {
    let (text, mods) = action.shortcut()?;
    Some(Command::Key {
        key: String::new(),
        text: text.to_owned(),
        mods: mods.to_vec(),
    })
}

// MARK: The view

struct App {
    helper: ChildStdin,
    keys: Option<Keymap<BrowserAction>>,
    quit_only: bool,
    grid: Arc<Mutex<Grid>>,
    /// Columns and rows of the terminal, and the pixels of one cell.
    size: (u16, u16),
    cell: (u16, u16),
    /// Frame pixels per pixel the terminal reports: 2 where it reports a
    /// Retina screen's cells in points, as Herdr and Rex do, else 1.
    up: u16,
    /// Mouse positions come in pixels (SGR-Pixels, mode 1016), not cells.
    pixel_mouse: bool,
    /// How many times smaller than the pane the helper draws: 1, except for
    /// a pane too big for one frame to fit in a message.
    reduce: u32,
    /// The button held since a press, so its release goes to the browser too.
    pressed: Option<MouseButton>,
    kitty: Kitty,
    /// The pictures in the terminal, by the row they show, and which row
    /// goes where. A frame that didn't fit is shown whole instead.
    pictures: HashMap<RowKey, kitty::Image>,
    rows: Vec<RowKey>,
    whole: Option<kitty::Image>,
    title: String,
    /// The terminal's title before the helper names one.
    default_title: &'static str,
    /// For messages: what the helper is, and the command that reopens it.
    what: &'static str,
    reopen: &'static str,
    answer: Answer,
    /// Text to put on the clipboard with OSC 52.
    copy: Option<String>,
    /// Replies to requests, from the threads that answer them.
    replies: Sender<Incoming>,
    quit: bool,
    log: BrowserLog,
    /// Updates drawn so far, counted for the log.
    drawn: u64,
    /// Rows uploaded since the last logged update, for the log.
    uploaded: u64,
    /// When a key or a click went to the helper, until the next update is
    /// drawn: the log says how long the pane took to answer.
    input_at: Option<std::time::Instant>,
}

impl App {
    fn send(&mut self, command: &Command) {
        // A helper that's gone shows up as `Incoming::Gone`; nothing to do here.
        if let Ok(mut line) = serde_json::to_vec(command) {
            line.push(b'\n');
            let _ = self
                .helper
                .write_all(&line)
                .and_then(|()| self.helper.flush());
        }
    }

    /// Device pixels per point, which the helper lays pages out at.
    fn scale(&self) -> u32 {
        u32::from(points_to_pixels(self.cell.1, self.up, screen_scale()))
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.size = (cols, rows);
        if let Ok(window) = crossterm::terminal::window_size()
            && window.width > 0
            && window.height > 0
            && window.columns > 0
            && window.rows > 0
        {
            self.cell = (window.width / window.columns, window.height / window.rows);
            // This size can come in other units than the font size the
            // pane started with, so how much larger to draw is worked out
            // again from it.
            self.up = sharpening(self.cell.1, screen_scale());
            self.log.line(&format!(
                "terminal reports {}x{} pixels for {}x{} cells",
                window.width, window.height, window.columns, window.rows
            ));
        }
        let cell = (self.cell.0 * self.up, self.cell.1 * self.up);
        let Ok(mut shared) = self.grid.lock() else {
            return;
        };
        let changed = (shared.cols, shared.rows, shared.cell) != (cols, rows, cell);
        if changed {
            *shared = Grid {
                cols,
                rows,
                cell,
                generation: shared.generation + 1,
            };
        }
        let grid = *shared;
        drop(shared);
        if changed {
            // Pictures are placed at the size they were made for.
            for (_, old) in self.pictures.drain() {
                self.kitty.free(old);
            }
            if let Some(old) = self.whole.take() {
                self.kitty.free(old);
            }
            self.rows.clear();
        }
        let (width, height) = grid.pixels();
        self.reduce = reduction(width, height);
        let command = Command::Resize {
            width: width / self.reduce,
            height: height / self.reduce,
            scale: f64::from(self.scale()) / f64::from(self.reduce),
        };
        self.log.line(&format!(
            "pane {cols}x{rows} cells of {}x{} pixels; sent {command:?}",
            cell.0, cell.1
        ));
        self.send(&command);
    }

    fn key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }
        self.input_at.get_or_insert_with(std::time::Instant::now);
        // `cmd` belongs to the page. Key bindings can't name it, so a plain
        // `z` binding would otherwise take `cmd+z` too.
        if key.modifiers.contains(KeyModifiers::SUPER) {
            if let Some(command) = page_key(&key) {
                self.send(&command);
            }
            return;
        }
        match leafs_key(self.keys.as_ref(), self.quit_only, &key) {
            Some(BrowserAction::Quit) => self.quit = true,
            Some(action) => {
                if let Some(command) = shortcut(action) {
                    self.send(&command);
                }
            }
            None => {
                if let Some(command) = page_key(&key) {
                    self.send(&command);
                }
            }
        }
    }

    /// The pixel a mouse report points at, in the frames the helper draws.
    fn pixel(&self, event: &MouseEvent) -> (u32, u32) {
        let (x, y) = self.pane_pixel(event);
        let up = u32::from(self.up);
        (x * up / self.reduce, y * up / self.reduce)
    }

    /// The pixel a mouse report points at, in the pane.
    fn pane_pixel(&self, event: &MouseEvent) -> (u32, u32) {
        if self.pixel_mouse {
            // crossterm takes one off the reported position, and Rex counts
            // pixels from 0, which comes out as the largest number.
            (
                u32::from(event.column.wrapping_add(1)),
                u32::from(event.row.wrapping_add(1)),
            )
        } else {
            let (w, h) = (u32::from(self.cell.0), u32::from(self.cell.1));
            (
                u32::from(event.column) * w + w / 2,
                u32::from(event.row) * h + h / 2,
            )
        }
    }

    fn mouse(&mut self, event: MouseEvent) {
        let (x, y) = self.pixel(&event);
        if matches!(event.kind, MouseEventKind::Down(_)) {
            self.input_at.get_or_insert_with(std::time::Instant::now);
            // Where a press lands, to tell a mouse reported in other units
            // than the cells: the terminal's numbers, and the pixel in the
            // frame they became.
            self.log.line(&format!(
                "press at column {} row {} ({} mouse), pixel {x},{y} of {:?}",
                event.column,
                event.row,
                if self.pixel_mouse { "pixel" } else { "cell" },
                self.grid
                    .lock()
                    .map(|grid| grid.pixels())
                    .unwrap_or_default()
            ));
        }
        let held = mods(event.modifiers);
        let step = 3 * i32::from(self.cell.1 * self.up) / self.reduce as i32;
        let mouse = |action, button: MouseButton, mods| Command::Mouse {
            action,
            button: button.into(),
            x,
            y,
            mods,
        };
        let scroll = |dx, dy, mods| Command::Scroll { x, y, dx, dy, mods };
        let command = match event.kind {
            MouseEventKind::Down(button) => {
                self.pressed = Some(button);
                mouse(MouseAction::Down, button, held)
            }
            MouseEventKind::Up(button) => {
                if self.pressed.take().is_none() {
                    return;
                }
                mouse(MouseAction::Up, button, held)
            }
            MouseEventKind::Drag(button) => mouse(MouseAction::Drag, button, held),
            MouseEventKind::Moved => mouse(MouseAction::Move, MouseButton::Left, held),
            MouseEventKind::ScrollDown => scroll(0, step, held),
            MouseEventKind::ScrollUp => scroll(0, -step, held),
            MouseEventKind::ScrollRight => scroll(step, 0, held),
            MouseEventKind::ScrollLeft => scroll(-step, 0, held),
        };
        self.send(&command);
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Title { title } => {
                // A page writes its title, and a control character in it
                // could end the terminal's title sequence early.
                let title: String = title.chars().filter(|c| !c.is_control()).collect();
                let title = match title.trim() {
                    "" | "browser" => self.default_title.to_owned(),
                    title => title.to_owned(),
                };
                if title != self.title {
                    let _ = queue!(io::stdout(), SetTitle(&title));
                    self.title = title;
                }
            }
            Event::Clipboard { text } => self.copy = Some(text),
            Event::Closed {} => self.quit = true,
        }
    }

    fn stopped(&self, why: String) -> ViewFailed {
        ViewFailed::HelperStopped {
            what: self.what,
            reopen: self.reopen,
            why,
        }
    }

    /// Answers a request on a thread: sending a question to the agent can
    /// take a moment. The reply goes back to the helper by `replies`.
    fn request(&self, line: String) {
        let replies = self.replies.clone();
        let answer = Arc::clone(&self.answer);
        std::thread::spawn(move || {
            if let Some(text) = answer(&line) {
                let _ = replies.send(Incoming::Reply(text));
            }
        });
    }

    /// Takes the latest update: uploads the rows the terminal lacks, and
    /// lets go of the ones no row shows any more.
    fn take_update(&mut self, slot: &Mutex<Option<(u64, Update)>>) -> bool {
        let Some((generation, update)) = slot.lock().ok().and_then(|mut slot| slot.take()) else {
            return false;
        };
        // Cut before the last resize: the rows it counts on were let go of.
        if self
            .grid
            .lock()
            .map_or(true, |grid| grid.generation != generation)
        {
            return false;
        }
        let cols = self.size.0;
        match update {
            Update::Whole(encoded) => {
                if let Some(old) = self.whole.take() {
                    self.kitty.free(old);
                }
                for (_, old) in self.pictures.drain() {
                    self.kitty.free(old);
                }
                self.rows.clear();
                self.whole = Some(self.kitty.upload_encoded(&encoded, cols, self.size.1, 1));
            }
            Update::Rows {
                rows,
                pictures,
                afresh,
            } => {
                if let Some(old) = self.whole.take() {
                    self.kitty.free(old);
                }
                if afresh {
                    for (_, old) in self.pictures.drain() {
                        self.kitty.free(old);
                    }
                    self.log
                        .line(&format!("sending all {} rows again", rows.len()));
                }
                let wanted: HashSet<RowKey> = rows.iter().copied().collect();
                for (key, encoded) in pictures {
                    if wanted.contains(&key) && !self.pictures.contains_key(&key) {
                        self.uploaded += 1;
                        let image = self.kitty.upload_encoded(&encoded, cols, 1, 1);
                        self.pictures.insert(key, image);
                    }
                }
                let gone: Vec<RowKey> = self
                    .pictures
                    .keys()
                    .filter(|key| !wanted.contains(key))
                    .copied()
                    .collect();
                for key in gone {
                    if let Some(old) = self.pictures.remove(&key) {
                        self.kitty.free(old);
                    }
                }
                self.rows = rows;
            }
        }
        self.drawn += 1;
        true
    }

    fn flush_pixels(&mut self) -> io::Result<()> {
        let (cols, rows) = self.size;
        let wanted: Vec<(kitty::Image, Rect)> = match self.whole {
            Some(image) => vec![(image, Rect::new(0, 0, cols, rows))],
            None => self
                .rows
                .iter()
                .enumerate()
                .filter_map(|(row, key)| {
                    let image = self.pictures.get(key)?;
                    Some((*image, Rect::new(0, u16::try_from(row).ok()?, cols, 1)))
                })
                .collect(),
        };
        self.kitty.flush(&mut io::stdout(), &wanted)
    }
}

/// How many times larger than the terminal's cells to draw frames. A cell
/// under 24 pixels tall on a Retina screen is measured in points, so frames
/// that size would be stretched over twice the pixels and blur. The
/// terminal scales each picture to the cells it's placed on, so a larger
/// frame comes out sharp.
fn sharpening(cell_height: u16, screen_scale: u16) -> u16 {
    if cell_height >= 24 {
        1
    } else {
        screen_scale.clamp(1, 2)
    }
}

/// Device pixels per point in frames drawn `up` times larger than cells
/// `cell_height` tall. A cell 24 pixels tall or more is taken to be in
/// device pixels already, as a terminal on a Retina screen reports them; a
/// smaller one is in points, and `up` turns it into device pixels.
fn points_to_pixels(cell_height: u16, up: u16, screen_scale: u16) -> u16 {
    if cell_height >= 24 {
        screen_scale.clamp(1, 2)
    } else {
        up
    }
}

/// Pixels per point on the main display: 2 on a Retina screen, else 1.
#[cfg(target_os = "macos")]
fn screen_scale() -> u16 {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut std::ffi::c_void;
        fn CGDisplayModeGetWidth(mode: *mut std::ffi::c_void) -> usize;
        fn CGDisplayModeGetPixelWidth(mode: *mut std::ffi::c_void) -> usize;
        fn CGDisplayModeRelease(mode: *mut std::ffi::c_void);
    }
    // SAFETY: plain CoreGraphics calls; the mode is checked for null and
    // released once read.
    unsafe {
        let mode = CGDisplayCopyDisplayMode(CGMainDisplayID());
        if mode.is_null() {
            return 1;
        }
        let (points, pixels) = (
            CGDisplayModeGetWidth(mode),
            CGDisplayModeGetPixelWidth(mode),
        );
        CGDisplayModeRelease(mode);
        if points > 0 && pixels >= points * 2 {
            2
        } else {
            1
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn screen_scale() -> u16 {
    1
}

/// The smallest whole factor that brings a `width` × `height` pane under
/// the largest frame the helper may send. The page lays out the same; it's
/// drawn with fewer pixels and stretched over the pane.
fn reduction(width: u32, height: u32) -> u32 {
    (1..)
        .find(|d| {
            let pixels = u64::from(width / d) * u64::from(height / d);
            pixels * 4 + 8 <= MAX_MESSAGE as u64
        })
        .unwrap_or(1)
}

/// Whether the terminal reports mouse positions in pixels (DECRQM for mode
/// 1016 answers 1 or 2 when it knows the mode, 3 when it's always on).
/// Debug builds go by cells: crossterm overflows on a position of 0 there.
fn pixel_mouse_supported() -> bool {
    !cfg!(debug_assertions)
        && crate::viewer::query_terminal("\x1b[?1016$p")
            .is_some_and(|reply| decrpm_supported(&reply, b"1016"))
}

fn decrpm_supported(reply: &[u8], mode: &[u8]) -> bool {
    let mut needle = b"[?".to_vec();
    needle.extend_from_slice(mode);
    needle.push(b';');
    let Some(at) = reply
        .windows(needle.len())
        .position(|window| window == needle.as_slice())
    else {
        return false;
    };
    matches!(reply.get(at + needle.len()), Some(b'1' | b'2' | b'3'))
}

/// Opens the page (or the start page) in this terminal until the person
/// closes it. `executable` is the unpacked WebKit helper.
/// A helper whose window a pane shows: the browser, or the simulator
/// (`simview`). Both speak the protocol above.
pub struct Pane {
    /// The helper with its own environment; this view sets its stdin,
    /// stdout and stderr, and whether the terminal is dark.
    pub command: Process,
    /// What messages call it: "the browser's page process".
    pub what: &'static str,
    /// The command that opens it again, for a message when it stops.
    pub reopen: &'static str,
    /// The terminal's title while it shows.
    pub title: &'static str,
    /// The environment variable that tells it the terminal is dark ("1")
    /// or light ("0").
    pub dark: &'static str,
    /// The browser's shortcuts. Without them every key goes to the helper,
    /// which closes the pane itself.
    pub keys: Option<Keymap<BrowserAction>>,
    /// Only the `quit` key of `keys` is leaf's, and every other key goes to
    /// the helper: the simulator has no page shortcuts, and a terminal
    /// usually keeps `cmd+w` for itself.
    pub quit_only: bool,
    /// Answers one of its requests, a JSON line, with a JSON line for it.
    pub answer: Answer,
}

/// How a pane answers its helper's requests. Answering can take a while
/// (sending a question to the agent), so it runs on a thread of its own.
pub type Answer = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub fn run(
    executable: &Path,
    url: Option<&str>,
    keys: Keymap<BrowserAction>,
    log: &BrowserLog,
) -> Result<(), ViewFailed> {
    let mut command = Process::new(executable);
    command
        .env("LEAF_BROWSER_SURFACE", "terminal")
        .env(
            "LEAF_AGENT",
            crate::agent::default_agent().unwrap_or_default(),
        )
        .env("LEAF_BROWSER_BAR", crate::browser::bar_path());
    if let Some(url) = url {
        command.env("LEAF_BROWSER_URL", url);
    }
    let answer: Answer = Arc::new(|line: &str| {
        // The pane is the browser now; there's no address line to show.
        crate::browser::answer(line, |_| {}).and_then(|reply| serde_json::to_string(&reply).ok())
    });
    show(
        Pane {
            command,
            what: "the browser's page process",
            reopen: "leaf browser",
            title: "leaf browser",
            dark: "LEAF_BROWSER_DARK",
            keys: Some(keys),
            quit_only: false,
            answer,
        },
        log,
    )
}

/// Shows a helper's window in this terminal until it closes.
pub fn show(pane: Pane, log: &BrowserLog) -> Result<(), ViewFailed> {
    let Pane {
        mut command,
        what,
        reopen,
        title,
        dark,
        keys,
        quit_only,
        answer,
    } = pane;
    let executable = PathBuf::from(command.get_program());
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            PopKeyboardEnhancementFlags
        );
        let _ = io::stdout().write_all(b"\x1b[?1016l");
        previous(info);
    }));
    // Cells are never drawn: ratatui only sets up the screen and puts it back.
    let _terminal = ratatui::init();
    let picker = crate::termpics::picker();
    let font = picker.font_size();
    log.line(&format!(
        "terminal: TERM={:?} TERM_PROGRAM={:?}; graphics {:?}, tmux {}, cell {}x{} pixels",
        std::env::var("TERM").unwrap_or_default(),
        std::env::var("TERM_PROGRAM").unwrap_or_default(),
        picker.protocol_type(),
        picker.tmux_detected(),
        font.width,
        font.height
    ));
    if picker.protocol_type() != ProtocolType::Kitty || picker.tmux_detected() {
        ratatui::restore();
        return Err(ViewFailed::NoGraphics);
    }
    // The Herdr app can report its cells in points (8x18 on a Retina
    // screen) and the mouse in pixels, and nothing it answers tells which:
    // read as points, every click landed twice as far from the corner,
    // past the buttons and the phone. Cells are the same unit for both.
    let in_points = font.height < 24 && screen_scale() > 1;
    let pixel_mouse = pixel_mouse_supported() && !(crate::termpics::herdr() && in_points);
    let light = crate::viewer::query_color_scheme();
    let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    log.line(&format!(
        "pixel mouse {pixel_mouse}, light theme {light:?}, keyboard enhancement {enhanced}; starting {}",
        executable.display()
    ));
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log.helper_stderr().map_or_else(Stdio::null, Stdio::from));
    if let Some(light) = light {
        command.env(dark, if light { "0" } else { "1" });
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            ratatui::restore();
            return Err(ViewFailed::Start {
                what,
                path: executable.display().to_string(),
                error,
            });
        }
    };
    let (Some(to_helper), Some(from_helper)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        ratatui::restore();
        return Err(ViewFailed::Start {
            what,
            path: executable.display().to_string(),
            error: io::Error::other("its input and output weren't connected"),
        });
    };
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    let cell = (font.width.max(1), font.height.max(1));
    let up = sharpening(cell.1, screen_scale());
    let grid = Arc::new(Mutex::new(Grid {
        cols,
        rows,
        cell: (cell.0 * up, cell.1 * up),
        generation: 0,
    }));
    let (sender, receiver) = mpsc::channel();
    let slot = Arc::new(Mutex::new(None));
    read_helper(
        from_helper,
        sender.clone(),
        Arc::clone(&slot),
        Arc::clone(&grid),
        log.clone(),
    );
    let mut app = App {
        helper: to_helper,
        keys,
        quit_only,
        grid,
        size: (cols, rows),
        cell,
        up,
        pixel_mouse,
        reduce: 1,
        pressed: None,
        kitty: Kitty::default(),
        pictures: HashMap::new(),
        rows: Vec::new(),
        whole: None,
        title: String::new(),
        default_title: title,
        what,
        reopen,
        answer,
        copy: None,
        replies: sender.clone(),
        quit: false,
        log: log.clone(),
        drawn: 0,
        uploaded: 0,
        input_at: None,
    };
    let setup = execute!(
        io::stdout(),
        crossterm::cursor::Hide,
        EnableMouseCapture,
        EnableBracketedPaste,
        SetTitle(title)
    )
    .and_then(|()| {
        if enhanced {
            execute!(
                io::stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )?;
        }
        if pixel_mouse {
            io::stdout().write_all(b"\x1b[?1016h")?;
            io::stdout().flush()?;
        }
        Ok(())
    });
    app.resize(cols, rows);
    let stop = Arc::new(AtomicBool::new(false));
    read_terminal(sender, Arc::clone(&stop));
    let result = setup
        .map_err(ViewFailed::from)
        .and_then(|()| event_loop(&mut app, &receiver, &slot));
    stop.store(true, Ordering::Relaxed);
    log.line(&format!(
        "closed after {} drawn updates: {result:?}",
        app.drawn
    ));
    let _ = app.kitty.flush(&mut io::stdout(), &[]);
    let _ = io::stdout().write_all(b"\x1b[?1016l");
    if enhanced {
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        crossterm::cursor::Show
    );
    ratatui::restore();
    // Dropping the app closes the helper's input, and the helper quits on
    // its own: the simulator's lets go of its control socket on the way.
    drop(app);
    end_helper(&mut child, Duration::from_secs(1));
    result
}

/// The action of leaf's own a key does, or `None` when it goes to the page.
fn leafs_key(
    keys: Option<&Keymap<BrowserAction>>,
    quit_only: bool,
    key: &KeyEvent,
) -> Option<BrowserAction> {
    let action = keys?.actions(key).first().copied()?;
    (!quit_only || action == BrowserAction::Quit).then_some(action)
}

/// Waits up to `grace` for the helper to quit, then kills it.
fn end_helper(child: &mut std::process::Child, grace: Duration) {
    let until = std::time::Instant::now() + grace;
    while std::time::Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn event_loop(
    app: &mut App,
    receiver: &Receiver<Incoming>,
    slot: &Mutex<Option<(u64, Update)>>,
) -> Result<(), ViewFailed> {
    while !app.quit {
        let first = match receiver.recv_timeout(IDLE) {
            Ok(incoming) => Some(incoming),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(app.stopped("its messages stopped".into()));
            }
        };
        // Everything already waiting is handled before drawing.
        for incoming in first
            .into_iter()
            .chain(std::iter::from_fn(|| receiver.try_recv().ok()))
        {
            match incoming {
                Incoming::Terminal(TermEvent::Key(key)) => app.key(key),
                Incoming::Terminal(TermEvent::Mouse(mouse)) => app.mouse(mouse),
                Incoming::Terminal(TermEvent::Paste(text)) => app.send(&Command::Text { text }),
                Incoming::Terminal(TermEvent::Resize(cols, rows)) => app.resize(cols, rows),
                Incoming::Terminal(TermEvent::FocusGained | TermEvent::FocusLost) => {}
                Incoming::TerminalFailed(error) => return Err(ViewFailed::Terminal(error)),
                Incoming::Event(event) => app.event(event),
                Incoming::Request(line) => app.request(line),
                Incoming::Reply(mut reply) => {
                    reply.push('\n');
                    let _ = app
                        .helper
                        .write_all(reply.as_bytes())
                        .and_then(|()| app.helper.flush());
                }
                Incoming::Frame => {}
                // Closing from the browser sends `Closed` first.
                Incoming::Gone(_) if app.quit => {}
                Incoming::Gone(why) => return Err(app.stopped(why)),
            }
            if app.quit {
                break;
            }
        }
        if app.take_update(slot) {
            // One synchronized update covers every row, so the terminal
            // never shows half of a change.
            let started = std::time::Instant::now();
            queue!(io::stdout(), BeginSynchronizedUpdate)?;
            let drawn = app.flush_pixels();
            let ended = execute!(io::stdout(), EndSynchronizedUpdate);
            drawn.and(ended)?;
            if let Some(input) = app.input_at.take() {
                app.log.line(&format!(
                    "drew update {} {} ms after input",
                    app.drawn,
                    input.elapsed().as_millis()
                ));
            }
            if browserlog::worth_logging(app.drawn) {
                app.log.line(&format!(
                    "drew update {}: {} new rows, written in {} ms",
                    app.drawn,
                    std::mem::take(&mut app.uploaded),
                    started.elapsed().as_millis()
                ));
            }
        } else {
            // Clears away replaced pictures once they've been covered long enough.
            app.flush_pixels()?;
        }
        if let Some(text) = app.copy.take() {
            let encoded = base64::engine::general_purpose::STANDARD.encode(text);
            let mut out = io::stdout();
            write!(out, "\x1b]52;c;{encoded}\x07")?;
            out.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_in_points_on_a_retina_screen_get_frames_twice_as_large() {
        // Herdr and Rex report 9x18 points on a Retina screen.
        assert_eq!(sharpening(18, 2), 2);
        // Ghostty reports 18x36 device pixels there.
        assert_eq!(sharpening(36, 2), 1);
        // Small cells on an ordinary screen are pixels already.
        assert_eq!(sharpening(18, 1), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_quits_on_its_own_when_it_can_and_is_killed_when_it_wont() {
        use std::process::{Command, Stdio};
        let mut polite = Command::new("/bin/sh")
            .args(["-c", "read -r _; exit 3"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        drop(polite.stdin.take());
        end_helper(&mut polite, Duration::from_secs(5));
        assert_eq!(polite.wait().unwrap().code(), Some(3));
        let mut stuck = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let started = std::time::Instant::now();
        end_helper(&mut stuck, Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(stuck.wait().unwrap().code(), None);
    }

    #[test]
    fn the_simulator_pane_closes_with_the_quit_key_and_passes_every_other_key_on() {
        let keys = Keymap::<BrowserAction>::with(&Default::default()).unwrap();
        let press = |code, modifiers| KeyEvent::new(code, modifiers);
        let ctrl_q = press(KeyCode::Char('q'), KeyModifiers::CONTROL);
        assert_eq!(
            leafs_key(Some(&keys), true, &ctrl_q),
            Some(BrowserAction::Quit)
        );
        assert_eq!(
            leafs_key(Some(&keys), false, &ctrl_q),
            Some(BrowserAction::Quit)
        );
        assert_eq!(leafs_key(None, false, &ctrl_q), None);
        for event in [
            press(KeyCode::Char('a'), KeyModifiers::NONE),
            press(KeyCode::Enter, KeyModifiers::NONE),
        ] {
            assert_eq!(leafs_key(Some(&keys), true, &event), None);
        }
        // A shortcut of the browser's is the page's in the simulator.
        let ctrl_r = press(KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(
            leafs_key(Some(&keys), false, &ctrl_r),
            Some(BrowserAction::Reload)
        );
        assert_eq!(leafs_key(Some(&keys), true, &ctrl_r), None);
    }

    #[test]
    fn a_pane_that_never_stays_still_is_still_sent_whole_every_few_seconds() {
        assert!(!due_afresh(Duration::from_millis(500)));
        assert!(!due_afresh(Duration::from_secs(4)));
        assert!(due_afresh(AFRESH_ANYWAY));
        assert!(due_afresh(Duration::from_secs(30)));
    }

    #[test]
    fn pages_are_laid_out_at_the_screens_pixels_per_point_whatever_unit_cells_come_in() {
        // Points on a Retina screen, drawn twice as large.
        assert_eq!(points_to_pixels(18, 2, 2), 2);
        // Device pixels on a Retina screen.
        assert_eq!(points_to_pixels(36, 1, 2), 2);
        // A large font on an ordinary screen stays at one pixel per point.
        assert_eq!(points_to_pixels(30, 1, 1), 1);
        assert_eq!(points_to_pixels(18, 1, 1), 1);
        // A pane that started in points and was resized into device pixels
        // ends with the same scale as one that started there.
        let up = sharpening(36, 2);
        assert_eq!((36 * up, points_to_pixels(36, up, 2)), (36, 2));
    }

    fn message(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![kind];
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    fn frame(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&width.to_le_bytes());
        body.extend_from_slice(&height.to_le_bytes());
        body.extend_from_slice(pixels);
        message(b'F', &body)
    }

    #[test]
    fn frames_events_and_requests_are_read_in_order_and_the_stream_ends_cleanly() {
        let mut stream = frame(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]);
        stream.extend(message(b'J', br#"{"title":{"title":"Example"}}"#));
        stream.extend(message(b'J', br#"{"agent":{}}"#));
        let mut reader = stream.as_slice();
        assert_eq!(
            Message::read(&mut reader).unwrap(),
            Some(Message::Frame {
                width: 2,
                height: 1,
                pixels: vec![1, 2, 3, 255, 4, 5, 6, 255],
            })
        );
        assert_eq!(
            Message::read(&mut reader).unwrap(),
            Some(Message::Event(Event::Title {
                title: "Example".into()
            }))
        );
        assert_eq!(
            Message::read(&mut reader).unwrap(),
            Some(Message::Request(r#"{"agent":{}}"#.into()))
        );
        assert_eq!(Message::read(&mut reader).unwrap(), None);
    }

    #[test]
    fn a_frame_whose_pixels_dont_match_its_size_is_refused() {
        let stream = frame(4, 4, &[0; 12]);
        assert!(Message::read(&mut stream.as_slice()).is_err());
    }

    #[test]
    fn an_event_from_a_newer_helper_is_skipped_and_the_next_one_read() {
        let mut stream = message(b'J', br#"{"something_new":{"x":1}}"#);
        stream.extend(message(b'J', br#"{"closed":{}}"#));
        assert_eq!(
            Message::read(&mut stream.as_slice()).unwrap(),
            Some(Message::Event(Event::Closed {}))
        );
    }

    #[test]
    fn input_is_one_tagged_json_object_each() {
        let json = |command: &Command| serde_json::to_string(command).unwrap();
        assert_eq!(
            json(&Command::Mouse {
                action: MouseAction::Down,
                button: Button::Left,
                x: 10,
                y: 20,
                mods: vec!["shift"],
            }),
            r#"{"op":"mouse","action":"down","button":"left","x":10,"y":20,"mods":["shift"]}"#
        );
        assert_eq!(
            json(&Command::Text { text: "hi".into() }),
            r#"{"op":"text","text":"hi"}"#
        );
    }

    #[test]
    fn typed_keys_reach_the_browser_with_cmd_for_super() {
        let key = |code, mods| KeyEvent::new(code, mods);
        assert_eq!(
            page_key(&key(KeyCode::Char('a'), KeyModifiers::SUPER)),
            Some(Command::Key {
                key: String::new(),
                text: "a".into(),
                mods: vec!["cmd"],
            })
        );
        assert_eq!(
            page_key(&key(KeyCode::BackTab, KeyModifiers::NONE)),
            Some(Command::Key {
                key: "tab".into(),
                text: String::new(),
                mods: vec!["shift"],
            })
        );
        assert_eq!(page_key(&key(KeyCode::F(13), KeyModifiers::NONE)), None);
    }

    #[test]
    fn keys_a_terminal_keeps_stand_in_for_the_browsers_cmd_shortcuts() {
        assert_eq!(
            shortcut(BrowserAction::SelectAll),
            Some(Command::Key {
                key: String::new(),
                text: "a".into(),
                mods: vec!["cmd"],
            })
        );
        assert_eq!(
            shortcut(BrowserAction::Point),
            Some(Command::Key {
                key: String::new(),
                text: "c".into(),
                mods: vec!["shift", "cmd"],
            })
        );
        assert_eq!(shortcut(BrowserAction::Quit), None);
    }

    fn filled(grid: Grid, fill: u8) -> Frame {
        let (width, height) = grid.pixels();
        Frame {
            width,
            height,
            pixels: vec![fill; (width * height * 4) as usize],
        }
    }

    /// Sets row `row` of `frame` to `value`.
    fn paint(frame: &mut Frame, grid: Grid, row: usize, value: u8) {
        let size = frame.width as usize * 4 * usize::from(grid.cell.1);
        frame.pixels[row * size..(row + 1) * size].fill(value);
    }

    fn rows_of(update: Update) -> (Vec<RowKey>, HashMap<RowKey, Encoded>) {
        match update {
            Update::Rows { rows, pictures, .. } => (rows, pictures),
            Update::Whole(_) => panic!("expected rows"),
        }
    }

    #[test]
    fn a_halved_frame_averages_each_square_of_four_pixels() {
        let frame = Frame {
            width: 2,
            height: 2,
            pixels: vec![
                0, 10, 200, 255, 4, 10, 200, 255, 8, 10, 0, 255, 12, 10, 0, 255,
            ],
        };
        assert_eq!(halved(&frame), (1, 1, vec![6, 10, 100, 255]));
    }

    #[test]
    fn a_picture_that_keeps_moving_goes_out_at_half_size_and_sharp_once_it_stops() {
        let grid = Grid {
            cols: 4,
            rows: 6,
            cell: (2, 4),
            generation: 0,
        };
        let mut cut = Rows {
            halve_moving: true,
            ..Rows::default()
        };
        let start = std::time::Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        // The first frame, and one that comes long after, go out row by row.
        assert!(matches!(
            cut.update_at(grid, &filled(grid, 1), at(0)),
            Some(Update::Rows { .. })
        ));
        assert!(matches!(
            cut.update_at(grid, &filled(grid, 2), at(500)),
            Some(Update::Rows { .. })
        ));
        // Frame after frame with every row new: the pane as one picture
        // at half size.
        let Some(Update::Whole(picture)) = cut.update_at(grid, &filled(grid, 3), at(520)) else {
            panic!("expected one half-size picture");
        };
        assert!(cut.blurred);
        assert_eq!(picture.size(), (4, 12));
        // A small change soon after goes out sharp: every row once more,
        // since the terminal holds only their half-size stand-ins.
        let mut small = filled(grid, 3);
        paint(&mut small, grid, 0, 9);
        let (rows, pictures) = rows_of(cut.update_at(grid, &small, at(540)).unwrap());
        assert!(!cut.blurred);
        assert_eq!(rows.len(), 6);
        assert_eq!(pictures.len(), 2);
    }

    #[test]
    fn a_scroll_sends_only_the_rows_that_come_into_view() {
        let grid = Grid {
            cols: 4,
            rows: 5,
            cell: (2, 3),
            generation: 0,
        };
        let mut frame = filled(grid, 0);
        for row in 0..5 {
            paint(&mut frame, grid, row, row as u8 + 1);
        }
        let mut cut = Rows::default();
        let (first, pictures) = rows_of(cut.update(grid, &frame).unwrap());
        assert_eq!(pictures.len(), 5);
        // Scrolled one row: rows 2 to 5 move up, a new row 6 comes in.
        let mut scrolled = filled(grid, 0);
        for row in 0..5 {
            paint(&mut scrolled, grid, row, row as u8 + 2);
        }
        let (rows, pictures) = rows_of(cut.update(grid, &scrolled).unwrap());
        assert_eq!(&rows[..4], &first[1..]);
        assert_eq!(pictures.keys().copied().collect::<Vec<_>>(), vec![rows[4]]);
        // Nothing changed: nothing to send.
        let (_, pictures) = rows_of(cut.update(grid, &scrolled).unwrap());
        assert!(pictures.is_empty());
    }

    #[test]
    fn rows_named_on_every_core_get_the_keys_one_core_gives_in_order() {
        let pixels: Vec<u8> = (0..37 * 16).map(|i| (i * 31 % 251) as u8).collect();
        let rows: Vec<&[u8]> = pixels
            .as_chunks::<16>()
            .0
            .iter()
            .map(|row| row.as_slice())
            .collect();
        let one: Vec<RowKey> = rows.iter().map(|row| row_key(row)).collect();
        assert_eq!(keys_of(&rows), one);
        assert!(keys_of(&[]).is_empty());
    }

    #[test]
    fn rows_that_look_alike_share_one_picture() {
        let grid = Grid {
            cols: 3,
            rows: 4,
            cell: (1, 2),
            generation: 0,
        };
        let mut cut = Rows::default();
        let (rows, pictures) = rows_of(cut.update(grid, &filled(grid, 9)).unwrap());
        assert_eq!(rows.len(), 4);
        assert_eq!(pictures.len(), 1);
    }

    #[test]
    fn a_frame_for_another_size_is_shown_whole_and_the_next_one_starts_over() {
        let grid = Grid {
            cols: 4,
            rows: 2,
            cell: (1, 1),
            generation: 0,
        };
        let mut cut = Rows::default();
        cut.update(grid, &filled(grid, 1));
        let odd = Frame {
            width: 3,
            height: 3,
            pixels: vec![0; 36],
        };
        assert!(matches!(cut.update(grid, &odd), Some(Update::Whole(_))));
        let (_, pictures) = rows_of(cut.update(grid, &filled(grid, 1)).unwrap());
        assert_eq!(pictures.len(), 1);
    }

    #[test]
    fn a_grid_back_at_an_earlier_size_sends_every_row_again() {
        let grid = Grid {
            cols: 4,
            rows: 2,
            cell: (1, 1),
            generation: 0,
        };
        let mut cut = Rows::default();
        cut.update(grid, &filled(grid, 1));
        let again = Grid {
            generation: 2,
            ..grid
        };
        let (_, pictures) = rows_of(cut.update(again, &filled(again, 1)).unwrap());
        assert_eq!(pictures.len(), 1);
    }

    #[test]
    fn a_pane_too_big_for_one_frame_is_drawn_smaller() {
        assert_eq!(reduction(2109, 1634), 1);
        let d = reduction(15360, 8640);
        assert!(d > 1);
        assert!(u64::from(15360 / d) * u64::from(8640 / d) * 4 + 8 <= MAX_MESSAGE as u64);
    }

    #[test]
    fn a_pane_sent_afresh_stays_afresh_when_a_newer_update_folds_in() {
        let picture = || Encoded::bgra(1, 1, &[0, 0, 0, 255]).unwrap();
        let mut waiting = Update::Rows {
            rows: vec![1, 2],
            pictures: HashMap::from([(1, picture()), (2, picture())]),
            afresh: false,
        }
        .afresh();
        // The newer one counts on rows 1 and 2 arriving anew.
        waiting.merge(Update::Rows {
            rows: vec![1, 3],
            pictures: HashMap::from([(3, picture())]),
            afresh: false,
        });
        let Update::Rows {
            pictures, afresh, ..
        } = waiting
        else {
            panic!("expected rows");
        };
        assert!(afresh);
        assert!(pictures.contains_key(&1) && pictures.contains_key(&3));
    }

    #[test]
    fn a_newer_update_keeps_the_pictures_an_unshown_one_brought_that_it_still_shows() {
        let picture = || Encoded::bgra(1, 1, &[0, 0, 0, 255]).unwrap();
        let mut waiting = Update::Rows {
            rows: vec![1, 2],
            pictures: HashMap::from([(1, picture()), (2, picture())]),
            afresh: false,
        };
        waiting.merge(Update::Rows {
            rows: vec![2, 3],
            pictures: HashMap::from([(3, picture())]),
            afresh: false,
        });
        let (rows, pictures) = rows_of(waiting);
        assert_eq!(rows, vec![2, 3]);
        assert!(pictures.contains_key(&2) && pictures.contains_key(&3));
        // Row 1 left the layout, so its picture is dropped.
        assert!(!pictures.contains_key(&1));
        let mut whole = Update::Whole(picture());
        whole.merge(Update::Rows {
            rows: vec![5],
            pictures: HashMap::from([(5, picture())]),
            afresh: false,
        });
        assert!(matches!(whole, Update::Rows { .. }));
    }

    #[test]
    fn pixel_mouse_counts_as_supported_only_when_the_terminal_knows_the_mode() {
        assert!(decrpm_supported(b"\x1b[?1016;2$y", b"1016"));
        assert!(decrpm_supported(b"\x1b[?1016;1$y", b"1016"));
        assert!(!decrpm_supported(b"\x1b[?1016;0$y", b"1016"));
        assert!(!decrpm_supported(b"\x1b[?1016;4$y", b"1016"));
        assert!(!decrpm_supported(b"", b"1016"));
    }
}
