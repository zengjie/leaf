//! Which picture protocol the terminal draws, for every view that shows
//! pictures (the reader, the board, the browser, pull request media, the
//! sponsors page).
//!
//! ratatui-image asks the terminal several questions at once and stops
//! reading at the reply to the last one, a status report. In the Herdr app
//! that isn't enough, for two reasons:
//!
//! - The Herdr window answers the status report before its reply to the
//!   Kitty question, so ratatui-image never sees Kitty.
//! - A new terminal's questions are answered by whoever shows it at that
//!   moment. When the window hasn't taken the terminal up yet, only
//!   herdr-core answers, and herdr-core doesn't answer Kitty. The window
//!   doesn't answer those questions later.
//!
//! So in a Herdr terminal leaf asks about Kitty again, every
//! `KITTY_ASK_EVERY`, until the window answers or `KITTY_WAIT` runs out.
//! The terminal's answer still decides; the environment only says when to
//! ask again.

use std::time::Duration;

use ratatui_image::picker::{Picker, ProtocolType};

/// How long to keep asking. The window answers within a millisecond once it
/// shows the terminal, and usually takes the terminal up within a tenth of a
/// second. Only a Herdr terminal that no window shows waits all of it.
const KITTY_WAIT: Duration = Duration::from_millis(1000);

/// How long to wait for an answer before asking again.
const KITTY_ASK_EVERY: Duration = Duration::from_millis(100);

/// How long to keep reading after the answer, so replies to the repeated
/// questions don't reach the view as key presses.
const KITTY_DRAIN: Duration = Duration::from_millis(50);

/// The same one-pixel query ratatui-image sends, with its image id.
const KITTY_QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

/// Asks the terminal what it can draw. Call it once the terminal is in raw
/// mode, as the views do after `ratatui::init`.
pub fn picker() -> Picker {
    let mut picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    if picker.protocol_type() != ProtocolType::Kitty
        && !picker.tmux_detected()
        && in_herdr(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
        && kitty_answers()
    {
        picker.set_protocol_type(ProtocolType::Kitty);
    }
    picker
}

/// Whether this runs in a Herdr app terminal, and not in tmux inside one.
pub fn herdr() -> bool {
    in_herdr(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
}

/// Whether this runs in a Herdr app terminal, and not in tmux inside one.
fn in_herdr(var: impl Fn(&str) -> Option<String>) -> bool {
    var("HC_TERMINAL_ID").is_some() && var("TMUX").is_none()
}

/// What the terminal said to the Kitty query in `seen`: `Some(true)` for
/// OK, `Some(false)` for an error, `None` while the reply hasn't arrived.
fn kitty_reply(seen: &[u8]) -> Option<bool> {
    const START: &[u8] = b"\x1b_Gi=31;";
    let at = seen.windows(START.len()).position(|w| w == START)? + START.len();
    let rest = &seen[at..];
    let end = rest.windows(2).position(|w| w == b"\x1b\\")?;
    Some(&rest[..end] == b"OK")
}

/// Asks this terminal about Kitty, in raw mode, as `ask_kitty` does.
#[cfg(unix)]
fn kitty_answers() -> bool {
    let raw_before = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
    if !raw_before && crossterm::terminal::enable_raw_mode().is_err() {
        return false;
    }
    let answer = ask_kitty(
        libc::STDIN_FILENO,
        &mut std::io::stdout(),
        KITTY_WAIT,
        KITTY_ASK_EVERY,
    );
    if !raw_before {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    answer
}

#[cfg(not(unix))]
fn kitty_answers() -> bool {
    false
}

/// Writes the Kitty query to `out` and reads `input` for the reply, asking
/// again each `every` until the reply comes or `wait` runs out. Reading
/// also takes in the late replies to ratatui-image's own queries and to the
/// repeated ones, which would otherwise reach the view as stray key presses.
#[cfg(unix)]
fn ask_kitty(
    input: std::os::fd::RawFd,
    out: &mut impl std::io::Write,
    wait: Duration,
    every: Duration,
) -> bool {
    use std::time::Instant;

    let ask = |out: &mut dyn std::io::Write| {
        out.write_all(KITTY_QUERY)
            .and_then(|()| out.flush())
            .is_ok()
    };
    let start = Instant::now();
    let deadline = start + wait;
    let mut next_ask = start;
    let mut drain_until = None;
    let mut seen = Vec::new();
    let mut answer = None;
    loop {
        let now = Instant::now();
        let until = match drain_until {
            Some(until) => until,
            None if now >= deadline => break,
            None => {
                if now >= next_ask {
                    if !ask(out) {
                        break;
                    }
                    next_ask = now + every;
                }
                next_ask.min(deadline)
            }
        };
        let left = until.saturating_duration_since(Instant::now());
        if drain_until.is_some() && left.is_zero() {
            break;
        }
        let mut fd = libc::pollfd {
            fd: input,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the length given.
        let ready = unsafe { libc::poll(&mut fd, 1, left.as_millis().max(1) as libc::c_int) };
        if ready < 0 {
            break;
        }
        if ready == 0 {
            continue;
        }
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is writable for its whole length.
        let read = unsafe { libc::read(input, buf.as_mut_ptr().cast(), buf.len()) };
        if read <= 0 {
            break;
        }
        seen.extend_from_slice(&buf[..read as usize]);
        if answer.is_none() {
            answer = kitty_reply(&seen);
            if answer.is_some() {
                drain_until = Some(Instant::now() + KITTY_DRAIN);
            }
        }
    }
    answer.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn herdrs_late_kitty_reply_is_found_after_its_status_report() {
        // What the Herdr app sends back, in its order: cell size, window
        // size, status report, then the Kitty reply, then device attributes.
        let herdr = b"\x1b[6;37;17t\x1b[4;1332;918t\x1b[0n\x1b_Gi=31;OK\x1b\\\x1b[?62;22c";
        assert_eq!(kitty_reply(herdr), Some(true));
        assert_eq!(
            kitty_reply(b"\x1b_Gi=31;ENOTSUPPORTED:no\x1b\\"),
            Some(false)
        );
        // Half a reply waits for the rest.
        assert_eq!(kitty_reply(b"\x1b[0n\x1b_Gi=31;O"), None);
        assert_eq!(kitty_reply(b"\x1b[0n\x1b[?62;22c"), None);
        // Another image id isn't the answer to this query.
        assert_eq!(kitty_reply(b"\x1b_Gi=7;OK\x1b\\"), None);
    }

    #[test]
    fn only_a_herdr_terminal_outside_tmux_asks_again() {
        assert!(in_herdr(env(&[("HC_TERMINAL_ID", "t7")])));
        assert!(!in_herdr(env(&[
            ("HC_TERMINAL_ID", "t7"),
            ("TMUX", "/tmp/s,1,0")
        ])));
        assert!(!in_herdr(env(&[("TERM_PROGRAM", "ghostty")])));
    }

    /// A pipe pair standing in for the terminal: leaf writes questions to
    /// one, and reads answers from the other.
    #[cfg(unix)]
    fn pipe() -> (std::fs::File, std::fs::File) {
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors pipe() writes.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: pipe() just opened both, and nothing else owns them.
        unsafe {
            (
                std::fs::File::from_raw_fd(fds[0]),
                std::fs::File::from_raw_fd(fds[1]),
            )
        }
    }

    /// Plays the Herdr window: it shows the terminal only from the question
    /// numbered `answers_from` on, and answers that one and every later one.
    /// Returns how many questions it saw.
    #[cfg(unix)]
    fn herdr_window(
        questions: std::fs::File,
        mut answers: std::fs::File,
        answers_from: Option<usize>,
    ) -> std::thread::JoinHandle<usize> {
        use std::io::{Read, Write};
        std::thread::spawn(move || {
            let mut questions = questions;
            let mut seen = Vec::new();
            let mut asked = 0;
            let mut buf = [0u8; 256];
            while let Ok(read) = questions.read(&mut buf) {
                if read == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..read]);
                while let Some(at) = seen
                    .windows(KITTY_QUERY.len())
                    .position(|w| w == KITTY_QUERY)
                {
                    seen.drain(..at + KITTY_QUERY.len());
                    asked += 1;
                    if answers_from.is_some_and(|from| asked >= from) {
                        let _ = answers.write_all(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c");
                    }
                }
            }
            asked
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_herdr_window_that_shows_the_terminal_late_answers_a_later_question() {
        use std::os::fd::AsRawFd;
        let (questions_in, mut questions_out) = pipe();
        let (answers_in, answers_out) = pipe();
        let window = herdr_window(questions_in, answers_out, Some(3));
        let started = std::time::Instant::now();
        let kitty = ask_kitty(
            answers_in.as_raw_fd(),
            &mut questions_out,
            Duration::from_millis(1000),
            Duration::from_millis(20),
        );
        let took = started.elapsed();
        drop(questions_out);
        assert!(kitty, "the third question is answered");
        assert!(
            took < Duration::from_millis(500),
            "it stops asking once answered, took {took:?}"
        );
        assert_eq!(window.join().unwrap(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_herdr_terminal_no_window_shows_gives_up_after_the_wait() {
        use std::os::fd::AsRawFd;
        let (questions_in, mut questions_out) = pipe();
        let (answers_in, answers_out) = pipe();
        let window = herdr_window(questions_in, answers_out, None);
        let kitty = ask_kitty(
            answers_in.as_raw_fd(),
            &mut questions_out,
            Duration::from_millis(200),
            Duration::from_millis(50),
        );
        drop(questions_out);
        assert!(!kitty);
        let asked = window.join().unwrap();
        assert!((3..=5).contains(&asked), "asked {asked} times in 200 ms");
    }
}
