//! Which picture protocol the terminal draws, for every view that shows
//! pictures (the reader, the board, the browser, pull request media, the
//! sponsors page).
//!
//! ratatui-image asks the terminal several questions at once and stops
//! reading at the reply to the last one, a status report. The Herdr app
//! answers that status report before its reply to the Kitty question, so
//! ratatui-image never sees Kitty there and falls back to half blocks. In a
//! Herdr terminal leaf asks about Kitty once more and waits for that reply
//! itself. The terminal's answer still decides; the environment only says
//! when to ask again.

use std::time::Duration;

use ratatui_image::picker::{Picker, ProtocolType};

/// How long to wait for the second Kitty reply. Herdr answers in about a
/// millisecond; a terminal without Kitty never answers, and only Herdr
/// terminals pay this wait.
const KITTY_WAIT: Duration = Duration::from_millis(300);

/// The same one-pixel query ratatui-image sends, with its image id.
const KITTY_QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

/// Asks the terminal what it can draw. Call it once the terminal is in raw
/// mode, as the views do after `ratatui::init`.
pub fn picker() -> Picker {
    let mut picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    if picker.protocol_type() != ProtocolType::Kitty
        && !picker.tmux_detected()
        && in_herdr(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
        && kitty_answers(KITTY_WAIT)
    {
        picker.set_protocol_type(ProtocolType::Kitty);
    }
    picker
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

/// Sends the Kitty query and reads stdin until its reply or `wait` runs out.
/// Reading also takes in the late reply to ratatui-image's own query, which
/// would otherwise reach the view as stray key presses.
#[cfg(unix)]
fn kitty_answers(wait: Duration) -> bool {
    use std::io::Write as _;
    use std::time::Instant;

    let raw_before = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
    if !raw_before && crossterm::terminal::enable_raw_mode().is_err() {
        return false;
    }
    let mut out = std::io::stdout();
    let asked = out
        .write_all(KITTY_QUERY)
        .and_then(|()| out.flush())
        .is_ok();
    let deadline = Instant::now() + wait;
    let mut seen = Vec::new();
    let mut answer = None;
    while asked && answer.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the length given.
        let ready = unsafe { libc::poll(&mut fd, 1, left.as_millis().max(1) as libc::c_int) };
        if ready <= 0 {
            break;
        }
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is writable for its whole length.
        let read = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
        if read <= 0 {
            break;
        }
        seen.extend_from_slice(&buf[..read as usize]);
        answer = kitty_reply(&seen);
    }
    if !raw_before {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    answer.unwrap_or(false)
}

#[cfg(not(unix))]
fn kitty_answers(_wait: Duration) -> bool {
    false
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
}
