//! The multiplexer leaf runs in, for handing work between the person and an
//! agent: Rex, the Herdr app, the older herdr multiplexer, or tmux. leaf opens
//! a review in a pane beside the agent, checks the pane is still there, and
//! types the review into the agent's pane. An agent that asks for a review
//! needs one of them; a person reviewing by hand in any terminal doesn't.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::agent;

/// Where leaf is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Host {
    Rex,
    /// The older herdr multiplexer, driven with `herdr pane …`.
    Herdr,
    Tmux,
    /// The Herdr desktop app. Its terminals run in herdr-core and have `hc`
    /// addresses such as `t7`: `herdr-app` arranges panes in the window, and
    /// `hc` checks a terminal and types into it.
    HerdrApp,
}

impl Host {
    /// The multiplexer this process runs in, from the variables each sets in
    /// its panes. Rex and herdr can run inside tmux, so they're asked first.
    /// herdr-core starts its terminals with a clean environment, so tmux
    /// variables beside `HC_TERMINAL_ID` mean tmux runs inside the Herdr
    /// terminal, and tmux is asked before it.
    pub fn detect() -> Option<Host> {
        Host::from_env(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
    }

    fn from_env(var: impl Fn(&str) -> Option<String>) -> Option<Host> {
        if var("REX_SESSION").is_some() || var("REX_BLOCK").is_some() {
            Some(Host::Rex)
        } else if var("HERDR_ENV").as_deref() == Some("1") && var("HERDR_PANE_ID").is_some() {
            Some(Host::Herdr)
        } else if var("TMUX").is_some() && var("TMUX_PANE").is_some() {
            Some(Host::Tmux)
        } else if var("HC_TERMINAL_ID").is_some() {
            Some(Host::HerdrApp)
        } else {
            None
        }
    }

    /// The multiplexer that owns pane `pane`. Inside tmux, a tmux pane id
    /// (`%N`) belongs to tmux even when Rex's variables reached this pane
    /// through tmux's session environment. An `hc` address (`t7`) belongs to
    /// the Herdr app even when tmux runs inside its terminal.
    pub fn for_pane(pane: &str) -> Option<Host> {
        Host::for_pane_from_env(pane, |name| {
            std::env::var(name).ok().filter(|v| !v.is_empty())
        })
    }

    fn for_pane_from_env(pane: &str, var: impl Fn(&str) -> Option<String>) -> Option<Host> {
        if pane.starts_with('%') && var("TMUX").is_some() {
            Some(Host::Tmux)
        } else if is_hc_address(pane) && var("HC_TERMINAL_ID").is_some() {
            Some(Host::HerdrApp)
        } else {
            Host::from_env(var)
        }
    }

    /// This process's own pane.
    pub fn own_pane(&self) -> Option<String> {
        let name = match self {
            Host::Rex => "REX_BLOCK",
            Host::Herdr => "HERDR_PANE_ID",
            Host::Tmux => "TMUX_PANE",
            Host::HerdrApp => "HC_TERMINAL_ID",
        };
        std::env::var(name).ok().filter(|pane| !pane.is_empty())
    }

    /// Opens a pane to the right of `beside` (or this pane) running `argv`
    /// in `dir`, focused, and returns its id. The pane closes when `argv`
    /// exits.
    pub fn split_beside(
        &self,
        beside: Option<&str>,
        dir: &Path,
        label: &str,
        argv: &[String],
    ) -> Result<String, String> {
        let beside = beside.map(str::to_owned).or_else(|| self.own_pane());
        match self {
            Host::Rex => agent::split_beside(beside.as_deref(), dir, label, argv),
            Host::Tmux => {
                let mut args = vec!["split-window", "-h", "-P", "-F", "#{pane_id}"];
                let dir = dir.display().to_string();
                args.extend(["-c", &dir]);
                if let Some(pane) = &beside {
                    args.extend(["-t", pane]);
                }
                let line = shell_line(argv);
                args.push(&line);
                let printed = output("tmux", &args, None)?;
                let pane = printed.trim();
                if pane.starts_with('%') {
                    Ok(pane.to_owned())
                } else {
                    Err(format!("tmux split-window printed no pane id: {printed}"))
                }
            }
            Host::Herdr => {
                let dir = dir.display().to_string();
                let mut args = vec!["pane", "split"];
                match &beside {
                    Some(pane) => args.extend(["--pane", pane]),
                    None => args.push("--current"),
                }
                args.extend(["--direction", "right", "--cwd", &dir, "--focus"]);
                let printed = output("herdr", &args, None)?;
                let pane = herdr_pane_id(&printed)
                    .ok_or_else(|| format!("herdr pane split printed no pane id: {printed}"))?;
                let _ = output("herdr", &["pane", "rename", &pane, label], None);
                // Replace the shell so the pane closes when the command exits.
                let line = format!("exec {}", shell_line(argv));
                if let Err(error) = output("herdr", &["pane", "run", &pane, &line], None) {
                    // The shell is still open. Keep the launch error if cleanup fails.
                    let _ = output("herdr", &["pane", "close", &pane], None);
                    return Err(error);
                }
                Ok(pane)
            }
            Host::HerdrApp => {
                // Codex and others run commands in a folder of their own, not
                // always the terminal's, so the pane changes to `dir` first.
                // `exec` closes the pane when leaf exits.
                let line = format!(
                    "cd {} && exec {}",
                    shell_line(&[dir.display().to_string()]),
                    shell_line(argv)
                );
                let program = ["/bin/sh", "-c", &line];
                let listed = output("herdr-app", &["ls"], None)?;
                let printed = match beside.as_deref().and_then(|t| herdr_app_pane(&listed, t)) {
                    Some(pane) => {
                        let args = serde_json::json!({
                            "direction": "right",
                            "pane": pane,
                            "argv": program,
                        });
                        output("herdr-app", &["do", "pane.split", &args.to_string()], None)?
                    }
                    // A terminal without a pane, such as an agent started
                    // with `hc run`, gets the review in a new tab.
                    None => {
                        let args = serde_json::json!({
                            "place": "tab",
                            "folder": dir,
                            "argv": program,
                            "name": label,
                        });
                        output(
                            "herdr-app",
                            &["do", "terminal.open", &args.to_string()],
                            None,
                        )?
                    }
                };
                let (pane, terminal) = herdr_app_opened(&printed)
                    .ok_or_else(|| format!("herdr-app printed no pane and terminal: {printed}"))?;
                let named = serde_json::json!({ "pane": pane, "name": label });
                let _ = output(
                    "herdr-app",
                    &["do", "pane.rename", &named.to_string()],
                    None,
                );
                Ok(terminal)
            }
        }
    }

    /// Whether pane `pane` is still open. When the multiplexer can't be
    /// asked, it's taken as open, so a waiter isn't cut short.
    pub fn is_open(&self, pane: &str) -> bool {
        self.check_open(pane).unwrap_or(true)
    }

    /// Whether pane `pane` is still open, or why that couldn't be found out
    /// (the multiplexer's command didn't start). `is_open` takes that as open.
    pub fn check_open(&self, pane: &str) -> Result<bool, String> {
        match self {
            Host::Rex => Ok(agent::block_open(pane)),
            Host::Tmux => {
                let out = run("tmux", &["display-message", "-p", "-t", pane, "#{pane_id}"])
                    .map_err(|e| format!("tmux didn't run: {e}"))?;
                Ok(out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == pane)
            }
            Host::Herdr => Ok(run("herdr", &["pane", "get", pane])
                .map_err(|e| format!("herdr didn't run: {e}"))?
                .status
                .success()),
            Host::HerdrApp => {
                let out = run("hc", &["get", pane, "--json"])
                    .map_err(|e| format!("hc didn't run: {e}"))?;
                Ok(out.status.success()
                    && hc_live(&String::from_utf8_lossy(&out.stdout)).unwrap_or(true))
            }
        }
    }

    /// Pastes `text` into pane `pane` and submits it, as if typed there.
    pub fn type_into(&self, pane: &str, text: &str) -> Result<(), String> {
        match self {
            Host::Rex => agent::deliver_to(pane, text)
                .map(drop)
                .map_err(|e| e.to_string()),
            Host::Tmux => {
                let pasted = text.replace("\u{1b}[201~", "");
                static DELIVERIES: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(0);
                let serial = DELIVERIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let buffer = format!("leaf-margin-{}-{serial}", std::process::id());
                output("tmux", &["load-buffer", "-b", &buffer, "-"], Some(&pasted))?;
                let pasted = output(
                    "tmux",
                    &["paste-buffer", "-p", "-d", "-b", &buffer, "-t", pane],
                    None,
                );
                if pasted.is_err() {
                    let _ = output("tmux", &["delete-buffer", "-b", &buffer], None);
                }
                pasted?;
                output("tmux", &["send-keys", "-t", pane, "Enter"], None).map(drop)
            }
            Host::Herdr => {
                let pasted = format!("\u{1b}[200~{}\u{1b}[201~", text.replace("\u{1b}[201~", ""));
                output("herdr", &["pane", "send-text", pane, &pasted], None)?;
                output("herdr", &["pane", "send-keys", pane, "Enter"], None).map(drop)
            }
            // hc pastes the text and presses Enter. It waits while someone is
            // typing a draft there, and refuses when the agent is blocked on a
            // question or permission, which leaf leaves to the person.
            Host::HerdrApp => output("hc", &["send", pane, text], None).map(drop),
        }
    }

    /// An agent pane in this window, other than this one, and the agent in it.
    pub fn find_agent(&self, agents: &agent::Agents<'_>) -> Option<(String, String)> {
        self.find_agent_in(agents, None)
    }

    pub(crate) fn find_agent_in(
        &self,
        agents: &agent::Agents<'_>,
        target: Option<&str>,
    ) -> Option<(String, String)> {
        let own = self.own_pane();
        let eligible =
            |pane: &String| Some(pane) != own.as_ref() && target.is_none_or(|id| id == pane);
        match self {
            Host::Rex => None,
            // Only agents in this terminal's own Herdr space: the person's
            // other spaces hold unrelated work. One in this tab first, as
            // the agent beside the pane is the one that opened it; a space
            // often holds several tabs, each with its own agent.
            Host::HerdrApp => {
                let own_id = own.as_deref()?;
                let me = output("hc", &["get", own_id, "--json"], None).ok()?;
                let space = hc_space(&me)?;
                let tab = hc_label(&me, "herdr.tab");
                let label = format!("herdr.space={space}");
                let listed = output("hc", &["ls", "--json", "--label", &label], None).ok()?;
                let others: Vec<(String, String)> = hc_agents(&listed, agents)
                    .into_iter()
                    .filter(|(terminal, _)| eligible(terminal))
                    .collect();
                let same_tab = |terminal: &str| {
                    tab.is_some()
                        && output("hc", &["get", terminal, "--json"], None)
                            .ok()
                            .and_then(|printed| hc_label(&printed, "herdr.tab"))
                            == tab
                };
                others
                    .iter()
                    .find(|(terminal, _)| same_tab(terminal))
                    .or_else(|| others.first())
                    .cloned()
            }
            Host::Herdr => {
                let listed = output("herdr", &["pane", "list"], None).ok()?;
                herdr_panes(&listed)
                    .into_iter()
                    .filter(|(pane, _)| eligible(pane))
                    .find_map(|(pane, reported)| {
                        let name = reported.or_else(|| {
                            let info =
                                output("herdr", &["pane", "process-info", "--pane", &pane], None)
                                    .ok()?;
                            herdr_foreground_agent(&info, agents)
                        })?;
                        Some((pane, agent::agent_id(&name).to_owned()))
                    })
            }
            Host::Tmux => {
                let listed = output(
                    "tmux",
                    &["list-panes", "-F", "#{pane_id}\t#{pane_pid}"],
                    None,
                )
                .ok()?;
                let processes = output("ps", &["-A", "-o", "pid=,ppid=,stat=,args="], None).ok()?;
                tmux_agents(&listed, &processes, agents)
                    .into_iter()
                    .find(|(pane, _)| eligible(pane))
            }
        }
    }
}

/// A command for `program`. Terminal ids repeat across herdr-core sessions,
/// so `hc` is pointed at the core that gave this terminal its id (the socket
/// in `HC_TERMINAL_SOCKET`) unless `HC_SOCKET` already names one.
fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    if program == "hc"
        && std::env::var_os("HC_SOCKET").is_none()
        && let Some(socket) = std::env::var_os("HC_TERMINAL_SOCKET").filter(|s| !s.is_empty())
    {
        command.env("HC_SOCKET", socket);
    }
    command
}

fn run(program: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
}

/// Runs `program`, feeding it `stdin`, and returns what it printed.
fn output(program: &str, args: &[&str], stdin: Option<&str>) -> Result<String, String> {
    let failed =
        |cause: String| format!("{program} {} failed: {cause}", args.first().unwrap_or(&""));
    let mut child = command(program)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(e.to_string()))?;
    if let (Some(text), Some(mut input)) = (stdin, child.stdin.take()) {
        input
            .write_all(text.as_bytes())
            .map_err(|e| failed(e.to_string()))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| failed(e.to_string()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let err = hc_error(&err).unwrap_or(err);
        Err(failed(if err.is_empty() {
            out.status.to_string()
        } else {
            err
        }))
    }
}

/// `argv` as one line for a POSIX shell or fish, each word single-quoted.
pub fn shell_line(argv: &[String]) -> String {
    argv.iter()
        .map(|word| format!("'{}'", word.replace('\'', r"'\''")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The new pane's id in `herdr pane split`'s JSON reply.
fn herdr_pane_id(printed: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(printed).ok()?;
    [
        "/result/pane/pane_id",
        "/pane/pane_id",
        "/result/pane_id",
        "/pane_id",
    ]
    .iter()
    .find_map(|at| value.pointer(at).and_then(|id| id.as_str()))
    .map(str::to_owned)
}

/// Whether `pane` is an `hc` terminal address: `t7`, or `machine/t7`.
fn is_hc_address(pane: &str) -> bool {
    let local = pane.rsplit('/').next().unwrap_or(pane);
    local.len() > 1
        && local.starts_with('t')
        && local[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
}

/// The pane showing terminal `terminal`, in `herdr-app ls`'s JSON reply.
fn herdr_app_pane(listed: &str, terminal: &str) -> Option<String> {
    fn walk(value: &serde_json::Value, terminal: &str) -> Option<String> {
        match value {
            serde_json::Value::Object(map) => {
                if map.get("terminal").and_then(|t| t.as_str()) == Some(terminal)
                    && let Some(pane) = map.get("pane").and_then(|p| p.as_str())
                {
                    return Some(pane.to_owned());
                }
                map.values().find_map(|v| walk(v, terminal))
            }
            serde_json::Value::Array(items) => items.iter().find_map(|v| walk(v, terminal)),
            _ => None,
        }
    }
    walk(&serde_json::from_str(listed).ok()?, terminal)
}

/// The new pane and its terminal, from `herdr-app do`'s JSON reply.
fn herdr_app_opened(printed: &str) -> Option<(String, String)> {
    let value: serde_json::Value = serde_json::from_str(printed).ok()?;
    let pane = value.get("pane")?.as_str()?.to_owned();
    let terminal = value.get("terminal")?.as_str()?.to_owned();
    Some((pane, terminal))
}

/// Whether `hc get --json` says the terminal is still running.
fn hc_live(printed: &str) -> Option<bool> {
    let value: serde_json::Value = serde_json::from_str(printed).ok()?;
    Some(value.get("state")?.as_str()? == "live")
}

/// The Herdr space a terminal belongs to, from `hc get --json`.
fn hc_space(printed: &str) -> Option<String> {
    hc_label(printed, "herdr.space")
}

/// A label of the terminal `hc get --json` printed, when set.
fn hc_label(printed: &str, name: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(printed).ok()?;
    value
        .get("labels")?
        .get(name)?
        .as_str()
        .filter(|label| !label.is_empty())
        .map(str::to_owned)
}

/// Live terminals in `hc ls --json` running an agent, with its name. An
/// agent is what Herdr calls one: a terminal whose program reports a status
/// (`working`, `idle`…), so every agent Herdr knows counts, Antigravity
/// and Kimi as much as Claude Code. One that hasn't reported yet counts when
/// leaf knows its program's name.
fn hc_agents(printed: &str, agents: &agent::Agents<'_>) -> Vec<(String, String)> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(printed) else {
        return Vec::new();
    };
    let listed = value
        .get("terminals")
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    listed
        .iter()
        .filter(|t| t.get("state").and_then(|s| s.as_str()) == Some("live"))
        .filter_map(|t| {
            let address = t.get("address")?.as_str()?;
            let program = t.get("agent")?.as_str()?;
            let reports = t
                .get("status")
                .and_then(|s| s.as_str())
                .is_some_and(|s| !s.is_empty());
            let name = match agents.name(program) {
                Some(name) => name.to_owned(),
                None if reports => program.to_owned(),
                None => return None,
            };
            Some((address.to_owned(), name))
        })
        .collect()
}

/// The message and hint in an `hc` error (`{"error": {...}}` on stderr).
fn hc_error(stderr: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(stderr).ok()?;
    let error = value.get("error")?;
    let message = error.get("message")?.as_str()?;
    Some(match error.get("hint").and_then(|h| h.as_str()) {
        Some(hint) if !hint.is_empty() => format!("{message} {hint}"),
        _ => message.to_owned(),
    })
}

/// Herdr's panes and any agent already identified by an integration.
fn herdr_panes(printed: &str) -> Vec<(String, Option<String>)> {
    fn walk(value: &serde_json::Value, out: &mut Vec<(String, Option<String>)>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(pane) = map.get("pane_id").and_then(|id| id.as_str()) {
                    let agent = map
                        .get("agent")
                        .and_then(|agent| agent.as_str())
                        .filter(|agent| !agent.is_empty())
                        .map(str::to_owned);
                    out.push((pane.to_owned(), agent));
                }
                map.values().for_each(|v| walk(v, out));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(printed) {
        walk(&value, &mut out);
    }
    out
}

fn herdr_foreground_agent(printed: &str, agents: &agent::Agents<'_>) -> Option<String> {
    let info: serde_json::Value = serde_json::from_str(printed).ok()?;
    let processes = info
        .pointer("/result/process_info/foreground_processes")?
        .as_array()?;
    processes.iter().find_map(|process| {
        let invoked = if let Some(argv) = process["argv"].as_array() {
            agent_in_args(argv.iter().map_while(serde_json::Value::as_str), agents)
        } else {
            process["cmdline"]
                .as_str()
                .and_then(|line| agent_in_args(line.split_whitespace(), agents))
        };
        invoked
            .or_else(|| process["argv0"].as_str().and_then(|exe| agents.name(exe)))
            .or_else(|| process["name"].as_str().and_then(|exe| agents.name(exe)))
            .map(str::to_owned)
    })
}

/// The agent named by an executable or the script an interpreter was given.
/// Other executables' arguments don't count, so `vim /usr/local/bin/claude`
/// isn't taken for Claude.
fn agent_in_args<'a, 'b>(
    mut words: impl Iterator<Item = &'b str>,
    agents: &'a agent::Agents<'_>,
) -> Option<&'a str> {
    let exe = words.next()?;
    if let Some(name) = agents.name(exe) {
        return Some(name);
    }
    let tag = Path::new(exe).file_name()?.to_str()?.to_ascii_lowercase();
    let interpreter = matches!(
        tag.as_str(),
        "node" | "bun" | "deno" | "python" | "python3" | "sh" | "bash" | "zsh"
    );
    interpreter
        .then(|| words.take(3).find_map(|word| agents.name(word)))
        .flatten()
}

/// The panes in `list-panes` output (`%id<TAB>pid`) that have an agent CLI
/// running under them, found in `ps -A -o pid=,ppid=,stat=,args=` output.
fn tmux_agents(panes: &str, processes: &str, agents: &agent::Agents<'_>) -> Vec<(String, String)> {
    let procs: Vec<(u32, u32, bool, &str)> = processes
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let ppid = parts.next()?.parse().ok()?;
            // Only a process in its terminal's foreground group (`+`) gets
            // what's typed into the pane. A stopped (Ctrl+Z) or background
            // agent doesn't: the shell would get the paste instead.
            let state = parts.next()?;
            let foreground = state.contains('+') && !state.starts_with('T');
            let args = line.trim_start();
            let args = args[args.find(char::is_whitespace)?..].trim_start();
            let args = args[args.find(char::is_whitespace)?..].trim_start();
            let args = args[args.find(char::is_whitespace)?..].trim_start();
            Some((pid, ppid, foreground, args))
        })
        .collect();
    // The pane's process and everything under it, nearest first.
    let agent_under = |root: u32| {
        let mut queue = vec![root];
        let mut visited = 0;
        while let Some(pid) = queue.pop() {
            visited += 1;
            if visited > 4096 {
                break;
            }
            for (child, parent, foreground, args) in &procs {
                if *child == pid
                    && *foreground
                    && let Some(name) = agent_in_args(args.split_whitespace(), agents)
                {
                    return Some(name.to_owned());
                }
                if *parent == pid && *child != pid {
                    queue.insert(0, *child);
                }
            }
        }
        None
    };
    panes
        .lines()
        .filter_map(|line| {
            let (pane, pid) = line.split_once('\t')?;
            let name = agent_under(pid.trim().parse().ok()?)?;
            Some((pane.to_owned(), name))
        })
        .collect()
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
    fn the_host_comes_from_the_panes_variables() {
        assert_eq!(Host::from_env(env(&[])), None);
        assert_eq!(
            Host::from_env(env(&[("TMUX", "/tmp/s,1,0"), ("TMUX_PANE", "%3")])),
            Some(Host::Tmux)
        );
        assert_eq!(
            Host::from_env(env(&[
                ("TMUX", "/tmp/s,1,0"),
                ("TMUX_PANE", "%3"),
                ("HERDR_ENV", "1"),
                ("HERDR_PANE_ID", "w1:p2"),
            ])),
            Some(Host::Herdr)
        );
        assert_eq!(
            Host::from_env(env(&[("HERDR_ENV", "1"), ("REX_SESSION", "s")])),
            Some(Host::Rex)
        );
        // Rex servers from preview.23 on set only REX_BLOCK in new panes.
        assert_eq!(
            Host::from_env(env(&[
                ("TMUX", "/tmp/s,1,0"),
                ("TMUX_PANE", "%3"),
                ("REX_BLOCK", "b")
            ])),
            Some(Host::Rex)
        );
        assert_eq!(Host::from_env(env(&[("TMUX", "/tmp/s,1,0")])), None);
    }

    #[test]
    fn a_tmux_pane_id_in_tmux_goes_through_tmux() {
        // tmux's session environment can carry Rex's variables into a pane.
        let leaked = [
            ("TMUX", "/tmp/s,1,0"),
            ("TMUX_PANE", "%23"),
            ("REX_BLOCK", "b"),
        ];
        assert_eq!(
            Host::for_pane_from_env("%22", env(&leaked)),
            Some(Host::Tmux)
        );
        assert_eq!(Host::for_pane_from_env("b", env(&leaked)), Some(Host::Rex));
        assert_eq!(
            Host::for_pane_from_env("%22", env(&[("REX_BLOCK", "b")])),
            Some(Host::Rex)
        );
    }

    #[test]
    fn commands_are_quoted_for_any_shell() {
        let argv = ["/opt/my leaf/leaf", "plan", "it's.md"].map(str::to_owned);
        assert_eq!(
            shell_line(&argv),
            r"'/opt/my leaf/leaf' 'plan' 'it'\''s.md'"
        );
    }

    #[test]
    fn herdr_replies_give_pane_ids_and_agents() {
        assert_eq!(
            herdr_pane_id(r#"{"result": {"pane": {"pane_id": "w1:p4"}}}"#),
            Some("w1:p4".into())
        );
        assert_eq!(herdr_pane_id("not json"), None);
        let listed = r#"{"result": {"panes": [
            {"pane_id": "w1:p1", "agent": "claude", "agent_status": "idle"},
            {"pane_id": "w1:p2", "agent": null},
            {"pane_id": "w1:p3", "agent": ""}
        ]}}"#;
        assert_eq!(
            herdr_panes(listed),
            vec![
                ("w1:p1".to_owned(), Some("claude".to_owned())),
                ("w1:p2".to_owned(), None),
                ("w1:p3".to_owned(), None),
            ]
        );
    }

    #[test]
    fn configured_agents_are_found_in_herdr_and_tmux_foreground_processes() {
        let entries = [crate::config::AgentConfig {
            name: "fx".into(),
            start: None,
        }];
        let agents = agent::Agents(&entries);
        let info = r#"{"result":{"process_info":{"foreground_processes":[
            {"name":"vim","argv":["vim","fx"]},
            {"name":"node","argv":["node","/path with spaces/fx.js"]}
        ]}}}"#;
        assert_eq!(herdr_foreground_agent(info, &agents).as_deref(), Some("fx"));
        assert_eq!(
            herdr_foreground_agent(info, &agent::Agents::default()),
            None
        );
        let processes = "100 1 Ss+ zsh\n101 100 S+ /opt/bin/fx\n102 200 S /opt/bin/fx\n";
        assert_eq!(
            tmux_agents("%1\t100\n%2\t200\n", processes, &agents),
            vec![("%1".into(), "fx".into())]
        );
        assert!(tmux_agents("%1\t100\n", processes, &agent::Agents::default()).is_empty());
    }

    #[test]
    fn tmux_panes_with_an_agent_under_them_are_found() {
        let panes = "%1\t100\n%2\t200\n%3\t300\n%4\t400\n%5\t500\n";
        let processes = "  100     1 Ss   -zsh
  101   100 S+   node /opt/homebrew/bin/codex
  200     1 Ss   -fish
  201   200 S+   vim /usr/local/bin/claude
  300     1 Ss   /bin/zsh
  301   300 S+   /Users/me/.local/bin/claude --resume
  400     1 Ss   /bin/zsh
  401   400 T    /Users/me/.local/bin/claude
  500     1 Ss+  /bin/zsh
  501   500 S    /Users/me/.local/bin/claude
";
        assert_eq!(
            tmux_agents(panes, processes, &agent::Agents::default()),
            vec![
                ("%1".to_owned(), "codex".to_owned()),
                ("%3".to_owned(), "claude".to_owned())
            ]
        );
    }

    #[test]
    fn a_herdr_app_terminal_is_found_by_its_hc_address() {
        assert_eq!(
            Host::from_env(env(&[("HC_TERMINAL_ID", "t7")])),
            Some(Host::HerdrApp)
        );
        assert_eq!(
            Host::from_env(env(&[
                ("HC_TERMINAL_ID", "t7"),
                ("TMUX", "/tmp/s,1,0"),
                ("TMUX_PANE", "%3"),
            ])),
            Some(Host::Tmux)
        );
        assert_eq!(
            Host::from_env(env(&[
                ("HC_TERMINAL_ID", "t7"),
                ("HERDR_ENV", "1"),
                ("HERDR_PANE_ID", "w1:p2"),
            ])),
            Some(Host::Herdr)
        );
        assert_eq!(
            Host::from_env(env(&[("HC_TERMINAL_ID", "t7"), ("REX_BLOCK", "b")])),
            Some(Host::Rex)
        );
    }

    #[test]
    fn an_hc_address_goes_to_the_herdr_app_even_from_tmux_inside_it() {
        let nested = [
            ("HC_TERMINAL_ID", "t7"),
            ("TMUX", "/tmp/s,1,0"),
            ("TMUX_PANE", "%3"),
        ];
        assert_eq!(
            Host::for_pane_from_env("t2mj", env(&nested)),
            Some(Host::HerdrApp)
        );
        assert_eq!(
            Host::for_pane_from_env("%3", env(&nested)),
            Some(Host::Tmux)
        );
        assert!(is_hc_address("t7"));
        assert!(is_hc_address("vps/t2mj"));
        assert!(!is_hc_address("t"));
        assert!(!is_hc_address("w1:p2"));
        assert!(!is_hc_address("%3"));
        assert!(!is_hc_address("tab-1"));
    }

    #[test]
    fn herdr_app_replies_give_the_agents_pane_and_the_new_terminal() {
        let listed = r#"{"spaces": [{"id": "sp1", "tabs": [{"id": "tb1", "terminals": [
            {"terminal": "t1", "pane": "p0c4", "sub_agents": []},
            {"terminal": "t12", "pane": "p1b2", "sub_agents": [{"terminal": "t13", "pane": null}]}
        ]}]}], "recent": []}"#;
        assert_eq!(herdr_app_pane(listed, "t12"), Some("p1b2".into()));
        assert_eq!(herdr_app_pane(listed, "t1"), Some("p0c4".into()));
        assert_eq!(herdr_app_pane(listed, "t13"), None);
        assert_eq!(herdr_app_pane(listed, "t9"), None);
        assert_eq!(
            herdr_app_opened(r#"{"pane": "pdc4", "terminal": "t3"}"#),
            Some(("pdc4".into(), "t3".into()))
        );
        assert_eq!(herdr_app_opened(r#"{"error": "no window"}"#), None);
    }

    #[test]
    fn hc_replies_say_whether_a_terminal_lives_and_which_are_agents() {
        assert_eq!(hc_live(r#"{"address": "t2", "state": "live"}"#), Some(true));
        assert_eq!(
            hc_live(r#"{"address": "t2", "state": "finished", "exit_code": 0}"#),
            Some(false)
        );
        assert_eq!(hc_live("not json"), None);
        assert_eq!(
            hc_space(r#"{"labels": {"herdr.space": "sp45", "where": "x"}}"#),
            Some("sp45".into())
        );
        assert_eq!(hc_space(r#"{"labels": {}}"#), None);
        assert_eq!(
            hc_label(
                r#"{"labels": {"herdr.space": "sp45", "herdr.tab": "tb7"}}"#,
                "herdr.tab"
            ),
            Some("tb7".into())
        );
        assert_eq!(
            hc_label(r#"{"labels": {"herdr.tab": ""}}"#, "herdr.tab"),
            None
        );
        let listed = r#"{"hidden_finished": 0, "terminals": [
            {"address": "t1", "agent": "zsh", "state": "live"},
            {"address": "t2", "agent": "codex", "state": "live"},
            {"address": "t3", "agent": "claude", "state": "finished"},
            {"address": "t4", "agent": "claude", "state": "live"},
            {"address": "t5", "agent": "antigravity", "state": "live", "status": "idle"},
            {"address": "t6", "agent": "env", "state": "live"}
        ]}"#;
        assert_eq!(
            hc_agents(listed, &agent::Agents::default()),
            vec![
                ("t2".to_owned(), "codex".to_owned()),
                ("t4".to_owned(), "claude".to_owned()),
                ("t5".to_owned(), "agy".to_owned())
            ]
        );
        assert_eq!(
            hc_error(
                r#"{"error": {"kind": "blocked", "message": "t2 is blocked (permission).", "hint": "Read its screen first."}}"#
            ),
            Some("t2 is blocked (permission). Read its screen first.".into())
        );
        assert_eq!(hc_error("plain words"), None);
    }
}
