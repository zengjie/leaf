//! Installs leaf as a mod of the Herdr app: a `leaf` folder in Herdr's `mods`.
//! Its `mod.json` adds Leaf actions to the command palette, each starting
//! leaf in a pane beside the focused one, in that terminal's folder, and
//! `link.js` opens file paths Cmd-clicked in a terminal in leaf beside it.
//! Both work in spaces on other machines too, with the leaf installed there.
//! On macOS the palette also opens `leaf browser`, beside the focused pane or
//! in a floating window, and a Cmd-clicked link to a server on this computer
//! (`http://localhost:3000`) opens in that window. `main.js` opens the window
//! when the mod is opened with `mod.open`. A second mod, `leaf-selection`,
//! reads the text selected in a terminal in that window (Leaf: Read
//! Selection).
//! Reviews an agent asks for don't need the mod: they go through `host.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAIN_JS: &str = include_str!("../herdr/leaf/main.js");
const LINK_JS: &str = include_str!("../herdr/leaf/link.js");
const SELECTION_JS: &str = include_str!("../herdr/leaf-selection/main.js");
/// Marks a mod folder as leaf's, so uninstall never removes someone else's
/// mod of the same name.
const MARK: &str = "leaf";

/// The mod folders leaf writes in Herdr's `mods`.
const LEAF_MOD: &str = "leaf";
const SELECTION_MOD: &str = "leaf-selection";

/// What `mod.open` shows while a launcher mod starts leaf in a window: a
/// view too small to see, which closes itself.
fn launcher_overlay() -> serde_json::Value {
    serde_json::json!({ "width": 1, "height": 1, "frame": "none" })
}

/// The shell that finds a leaf to run: `sh -c <this> leaf <bin> <args…>`
/// runs `bin` with the arguments, or else the leaf on that machine's PATH
/// or in the usual install folders. Palette actions and Cmd-clicks run on
/// the machine of their space, where `bin` may not be, and `bin` itself may
/// have moved since the mod was written. One list serves both.
macro_rules! find_leaf {
    () => {
        r#"bin=$1; shift
for leaf in "$bin" "$(command -v leaf)" "$HOME/.cargo/bin/leaf" "$HOME/.local/bin/leaf" /usr/local/bin/leaf /opt/homebrew/bin/leaf; do
  [ -n "$leaf" ] && [ -x "$leaf" ] && exec "$leaf" "$@"
done
"#
    };
}

/// How a palette action starts leaf: `sh -c LAUNCH leaf <bin> <args…>`.
/// With no leaf found, the pane says so and stays open until Enter.
const LAUNCH: &str = concat!(
    find_leaf!(),
    r#"echo "leaf: leaf isn't installed on $(uname -n), so this Leaf action can't start. Install it there with \`cargo install leaf-reader\`, then run the action again." >&2
printf 'Press Enter to close this pane.' >&2
read -r _
"#
);

/// How `link.js` asks leaf about a click: the same search, ending with
/// status 127 when no leaf is found, so the click goes to Herdr's opener.
const FIND_LEAF: &str = concat!(find_leaf!(), "exit 127\n");

/// The palette actions: title, leaf's arguments, search words.
const ACTIONS: &[(&str, &[&str], &str)] = &[
    (
        "Leaf: Open Document…",
        &[],
        "leaf pdf markdown epub word powerpoint excel slides spreadsheet read document article book file picker",
    ),
    (
        "Leaf: Open Whiteboard",
        &["board"],
        "leaf whiteboard board excalidraw sketch draw diagram canvas",
    ),
    (
        "Leaf: Review Diff",
        &["diff"],
        "leaf diff review pull request patch git changes",
    ),
    (
        "Leaf: Review Staged Changes",
        &["diff", "--staged"],
        "leaf diff staged index commit review",
    ),
    (
        "Leaf: Review This Branch",
        &["diff", "--branch"],
        "leaf diff branch pull request pr review",
    ),
    (
        "Leaf: Review Changes",
        &["review"],
        "leaf review margin changes files agent approve request changes overview",
    ),
    (
        "Leaf: Pull Requests & Issues",
        &["pr"],
        "leaf pr pull request issue issues github review merge squash rebase checks timeline branch",
    ),
];

/// The palette actions for what runs only on macOS: the browser and the
/// simulators. Each opens beside the focused pane, as the others do.
const MAC_ACTIONS: &[(&str, &[&str], &str)] = &[
    (
        "Leaf: Open Browser",
        &["browser"],
        "leaf browser web page url localhost dev server preview webkit",
    ),
    (
        "Leaf: Open Simulator…",
        &["sim", "open"],
        "leaf simulator ios iphone xcode android emulator device app simctl 3d",
    ),
    (
        "Leaf: Open Android Simulator",
        &["sim", "open", "--android"],
        "leaf simulator android emulator adb pixel galaxy device app 3d",
    ),
];

/// The palette action that reads the selected text in a window.
const SELECTION_ACTION: (&str, &str) = (
    "Leaf: Read Selection",
    "leaf read selection selected text markdown agent answer output window",
);

/// The palette action that opens `leaf browser` in a floating window.
const BROWSER_WINDOW_ACTION: (&str, &str) = (
    "Leaf: Open Browser in a Window",
    "leaf browser web page url localhost dev server preview webkit float floating window",
);

/// The links a Cmd-click offers to `leaf browser`: http and https links to a
/// server on this computer. Other links open in the person's own browser.
const LOCAL_URLS: &str =
    r"^https?://(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\]|[^/:]+\.localhost)(:[0-9]+)?([/?#]|$)";

/// The paths a Cmd-click offers to leaf: every local file. `link.js` asks
/// `leaf herdr reads` and passes folders and files leaf refuses (binaries,
/// old Office formats) back to Herdr's usual opener.
const LINKS: &str = ".";

/// Herdr's folder: `HERDR_APP_HOME`, else `~/.config/herdr-app`.
fn herdr_home() -> Result<PathBuf, String> {
    if let Some(home) = std::env::var_os("HERDR_APP_HOME").filter(|h| !h.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    let home =
        std::env::var_os("HOME").ok_or("HOME isn't set, so Herdr's folder can't be found")?;
    Ok(PathBuf::from(home).join(".config").join("herdr-app"))
}

/// `mod.json` for the leaf at `bin`.
fn mod_json(bin: &Path) -> String {
    let bin = bin.display().to_string();
    let mac: &[(&str, &[&str], &str)] = if cfg!(target_os = "macos") {
        MAC_ACTIONS
    } else {
        &[]
    };
    let mut palette: Vec<serde_json::Value> = ACTIONS
        .iter()
        .chain(mac)
        .map(|(title, args, words)| {
            let mut argv: Vec<String> = ["/bin/sh", "-c", LAUNCH, "leaf", &bin]
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect();
            argv.extend(args.iter().map(|arg| (*arg).to_owned()));
            serde_json::json!({
                "title": title,
                "command": "terminal.open",
                "args": { "argv": argv, "place": "right", "name": "leaf" },
                "group": "Leaf",
                "words": words,
            })
        })
        .collect();
    let opens = |(title, words): (&str, &str), name: &str| {
        serde_json::json!({
            "title": title,
            "command": "mod.open",
            "args": { "name": name },
            "group": "Leaf",
            "words": words,
        })
    };
    if !mac.is_empty() {
        palette.push(opens(BROWSER_WINDOW_ACTION, LEAF_MOD));
    }
    palette.push(opens(SELECTION_ACTION, SELECTION_MOD));
    let value = serde_json::json!({
        "place": "none",
        "overlay": launcher_overlay(),
        "installed_by": MARK,
        "leaf": bin,
        "palette": palette,
        "link_handlers": link_handlers(cfg!(target_os = "macos")),
    });
    let mut text = serde_json::to_string_pretty(&value).unwrap_or_default();
    text.push('\n');
    text
}

/// Which Cmd-clicks Herdr passes to `link.js`: every file, and with the
/// browser, links to this computer's servers.
fn link_handlers(browser: bool) -> serde_json::Value {
    let mut rules = vec![serde_json::json!({ "kind": "file", "pattern": LINKS })];
    if browser {
        rules.push(serde_json::json!({ "kind": "url", "pattern": LOCAL_URLS }));
    }
    serde_json::Value::Array(rules)
}

/// A script with the path of the leaf at `bin` in place of `"__LEAF__"`.
fn with_leaf(script: &str, bin: &Path) -> String {
    let quoted = serde_json::to_string(&bin.display().to_string()).unwrap_or_default();
    script.replace("\"__LEAF__\"", &quoted)
}

/// `link.js` for the leaf at `bin`.
fn link_js(bin: &Path) -> String {
    let find = serde_json::to_string(FIND_LEAF).unwrap_or_default();
    with_leaf(LINK_JS, bin).replace("\"__FIND_LEAF__\"", &find)
}

/// `mod.json` for the leaf-selection mod.
fn selection_json(bin: &Path) -> String {
    let value = serde_json::json!({
        "place": "none",
        "installed_by": MARK,
        "leaf": bin.display().to_string(),
        "overlay": launcher_overlay(),
    });
    let mut text = serde_json::to_string_pretty(&value).unwrap_or_default();
    text.push('\n');
    text
}

/// A mod folder leaf writes, and its files with their text. `mod.json` is
/// last, so a mod.json that's there means the scripts are too.
type Mod = (&'static str, Vec<(&'static str, String)>);

/// Every mod folder leaf writes.
fn mods(bin: &Path) -> [Mod; 2] {
    [
        (
            LEAF_MOD,
            vec![
                ("main.js", with_leaf(MAIN_JS, bin)),
                ("link.js", link_js(bin)),
                ("mod.json", mod_json(bin)),
            ],
        ),
        (
            SELECTION_MOD,
            vec![
                ("main.js", SELECTION_JS.to_owned()),
                ("mod.json", selection_json(bin)),
            ],
        ),
    ]
}

/// The leaf binary an installed `mod.json` starts, when leaf wrote it.
fn installed_bin(text: &str) -> Option<PathBuf> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    if value.get("installed_by")?.as_str()? != MARK {
        return None;
    }
    // Mods from before the launcher started the binary as the first argument.
    value
        .get("leaf")
        .or_else(|| value.pointer("/palette/0/args/argv/0"))?
        .as_str()
        .map(PathBuf::from)
}

fn this_leaf() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("could not find this leaf binary: {e}"))
}

/// Asks Herdr to load the mod once, as `herdr-app check` does. A machine
/// without `herdr-app` on PATH skips the check.
fn herdr_check(dir: &Path) -> Result<(), String> {
    let out = match Command::new("herdr-app")
        .arg("check")
        .arg(dir)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => out,
        Err(_) => return Ok(()),
    };
    if out.status.success() {
        Ok(())
    } else {
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Err(said.trim().to_owned())
    }
}

/// `leaf herdr install`.
pub fn install() -> Result<String, String> {
    install_in(&herdr_home()?, &this_leaf()?, herdr_check)
}

fn install_in(
    home: &Path,
    bin: &Path,
    check: impl Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    if !home.is_dir() {
        return Err(format!(
            "Herdr's folder {} isn't there. Open the Herdr app once, then run `leaf herdr install` again. Set HERDR_APP_HOME if Herdr uses another folder.",
            home.display()
        ));
    }
    let next = mods(bin);
    for (name, _) in &next {
        let dir = home.join("mods").join(name);
        if let Ok(text) = fs::read_to_string(dir.join("mod.json"))
            && installed_bin(&text).is_none()
        {
            return Err(format!(
                "{} holds a mod leaf didn't write, so it was left alone. Move it, then run `leaf herdr install` again.",
                dir.display()
            ));
        }
    }
    let before: Vec<Vec<Option<String>>> = next
        .iter()
        .map(|(name, files)| {
            let dir = home.join("mods").join(name);
            files
                .iter()
                .map(|(file, _)| fs::read_to_string(dir.join(file)).ok())
                .collect()
        })
        .collect();
    // Put back what was there, so Herdr keeps loading the last good mods.
    let restore = || {
        for ((name, files), old) in next.iter().zip(&before) {
            let dir = home.join("mods").join(name);
            for ((file, _), old) in files.iter().zip(old) {
                let _ = match old {
                    Some(text) => fs::write(dir.join(file), text),
                    None => fs::remove_file(dir.join(file)),
                };
            }
            let _ = fs::remove_dir(&dir);
        }
    };
    for (name, files) in &next {
        let dir = home.join("mods").join(name);
        let write = || -> std::io::Result<()> {
            fs::create_dir_all(&dir)?;
            files
                .iter()
                .try_for_each(|(file, text)| fs::write(dir.join(file), text))
        };
        if let Err(e) = write() {
            restore();
            return Err(format!("couldn't write {} ({e})", dir.display()));
        }
    }
    for (name, _) in &next {
        if let Err(said) = check(&home.join("mods").join(name)) {
            restore();
            return Err(format!(
                "Herdr didn't accept the Leaf mod, so nothing was changed. `herdr-app check` said: {said}"
            ));
        }
    }
    let dir = home.join("mods").join(LEAF_MOD);
    Ok(format!(
        "Leaf is in the Herdr app's command palette. Press cmd+shift+p and type Leaf.\n  Leaf: Open Document… browses for a file and reads it in a pane beside you.\n  Leaf: Open Whiteboard starts a new whiteboard in the pane's folder.\n  Leaf: Review Diff, Review Staged Changes and Review This Branch open the diff viewer.\n  Leaf: Review Changes reviews the changes and sends the verdict to an agent in this space.\n  Leaf: Pull Requests & Issues lists the pull requests and issues that concern you.\n  Leaf: Read Selection reads the text selected in a terminal, such as an agent's answer, in a floating window.\n{browser}Cmd-click a file path in a terminal to read it in leaf in a floating window, source code included; Embed in its bar moves it into a pane beside the terminal. Folders and binary files keep Herdr's usual opener.\nIn a space on another machine, the actions and Cmd-click start the leaf installed there.\nAn agent in Herdr can also run `leaf review` or `leaf plan` itself: the review opens beside it and comes back as its next message.\nThe mod is in {}.",
        dir.display(),
        browser = if cfg!(target_os = "macos") {
            "  Leaf: Open Browser opens leaf's browser beside you, and Open Browser in a Window over the panes. Cmd-click a link to a server on this computer, such as http://localhost:3000, to open it in that window.\n  Leaf: Open Simulator… and Open Android Simulator show a simulator on a 3D phone beside you.\n"
        } else {
            ""
        },
    ))
}

/// `leaf herdr uninstall`.
pub fn uninstall() -> Result<String, String> {
    uninstall_in(&herdr_home()?)
}

fn uninstall_in(home: &Path) -> Result<String, String> {
    let ours = |name: &str| {
        let dir = home.join("mods").join(name);
        let text = fs::read_to_string(dir.join("mod.json")).ok()?;
        Some((dir, installed_bin(&text).is_some()))
    };
    let found: Vec<(PathBuf, bool, Vec<&str>)> = mods(Path::new(""))
        .into_iter()
        .filter_map(|(name, files)| {
            let (dir, mine) = ours(name)?;
            Some((dir, mine, files.into_iter().map(|(file, _)| file).collect()))
        })
        .collect();
    if found.is_empty() {
        return Ok("Leaf isn't in the Herdr app's command palette. Nothing was changed.".into());
    }
    if let Some((dir, ..)) = found.iter().find(|(_, mine, _)| !mine) {
        return Err(format!(
            "{} holds a mod leaf didn't write, so it was left alone.",
            dir.display()
        ));
    }
    for (dir, _, files) in &found {
        // mod.json goes first, so a folder left half removed isn't a mod any
        // more. Only leaf's files go; anything else someone put there stays.
        let mut files = files.clone();
        files.reverse();
        for name in files {
            match fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!(
                        "couldn't remove the Leaf mod from {} ({e})",
                        dir.display()
                    ));
                }
                _ => {}
            }
        }
        // Herdr writes type files and a jsconfig.json into every mod folder;
        // without them the folder is empty again and goes too.
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == "jsconfig.json" || name.ends_with(".d.ts") {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        let _ = fs::remove_dir(dir);
    }
    Ok("Leaf is out of the Herdr app's command palette and terminal links.".into())
}

/// Brings an installed mod up to this leaf's own, as `plugin::refresh` does
/// for Rex. Only the leaf the mod starts does it, so a development build run
/// by hand leaves the installed mod alone. `true` when it changed.
pub fn refresh() -> Result<bool, String> {
    refresh_in(&herdr_home()?, &this_leaf()?)
}

fn refresh_in(home: &Path, this: &Path) -> Result<bool, String> {
    let Ok(text) = fs::read_to_string(home.join("mods").join(LEAF_MOD).join("mod.json")) else {
        return Ok(false);
    };
    let Some(bin) = installed_bin(&text) else {
        return Ok(false);
    };
    let same = |a: &Path, b: &Path| match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if !same(&bin, this) {
        return Ok(false);
    }
    let mut changed = false;
    for (name, files) in mods(&bin) {
        let dir = home.join("mods").join(name);
        // A folder of the same name someone else wrote stays theirs.
        if let Ok(text) = fs::read_to_string(dir.join("mod.json"))
            && installed_bin(&text).is_none()
        {
            continue;
        }
        let current = |file: &str| fs::read_to_string(dir.join(file)).ok();
        if files
            .iter()
            .all(|(file, text)| current(file).as_deref() == Some(text.as_str()))
        {
            continue;
        }
        fs::create_dir_all(&dir)
            .and_then(|()| {
                files
                    .iter()
                    .try_for_each(|(file, text)| fs::write(dir.join(file), text))
            })
            .map_err(|e| format!("couldn't update {} ({e})", dir.display()))?;
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let dir =
                std::env::temp_dir().join(format!("leaf-herdrmod-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn palette_actions_open_this_leaf_beside_the_focused_pane_or_in_a_window() {
        let text = mod_json(Path::new("/opt/my leaf/leaf"));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["place"], "none");
        let palette = value["palette"].as_array().unwrap();
        // The browser, beside the pane or in a window, and the simulators
        // are macOS only.
        let browser = cfg!(target_os = "macos");
        assert_eq!(
            palette.len(),
            ACTIONS.len() + 1 + usize::from(browser) * (MAC_ACTIONS.len() + 1)
        );
        assert_eq!(
            palette
                .iter()
                .any(|e| e["title"] == "Leaf: Open Android Simulator"
                    && e["args"]["argv"][7] == "--android"),
            browser
        );
        assert_eq!(
            palette.iter().any(|e| e["title"] == "Leaf: Open Browser"),
            browser
        );
        let (window, beside): (Vec<_>, Vec<_>) =
            palette.iter().partition(|e| e["command"] == "mod.open");
        let opens = |title: &str| {
            window
                .iter()
                .find(|e| e["title"] == title)
                .map(|e| e["args"]["name"].clone())
        };
        assert_eq!(opens("Leaf: Read Selection"), Some("leaf-selection".into()));
        assert_eq!(
            opens("Leaf: Open Browser in a Window"),
            browser.then(|| "leaf".into())
        );
        // Both launchers can be opened with mod.open.
        assert!(value["overlay"].is_object());
        let selection: serde_json::Value =
            serde_json::from_str(&selection_json(Path::new("/opt/my leaf/leaf"))).unwrap();
        assert!(selection["overlay"].is_object());
        for entry in beside {
            assert_eq!(entry["command"], "terminal.open");
            assert_eq!(entry["args"]["place"], "right");
            assert_eq!(entry["args"]["argv"][2], LAUNCH);
            assert_eq!(entry["args"]["argv"][4], "/opt/my leaf/leaf");
            assert!(entry["title"].as_str().unwrap().starts_with("Leaf: "));
        }
        let review = palette
            .iter()
            .find(|e| e["title"] == "Leaf: Review Changes")
            .unwrap();
        assert_eq!(
            review["args"]["argv"],
            serde_json::json!([
                "/bin/sh",
                "-c",
                LAUNCH,
                "leaf",
                "/opt/my leaf/leaf",
                "review"
            ])
        );
        assert_eq!(
            installed_bin(&text),
            Some(PathBuf::from("/opt/my leaf/leaf"))
        );
    }

    #[cfg(unix)]
    fn launch(bin: &str, home: &Path, path: &str) -> std::process::Output {
        Command::new("/bin/sh")
            .args(["-c", LAUNCH, "leaf", bin, "--version"])
            .env("HOME", home)
            .env("PATH", path)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_palette_action_starts_the_leaf_on_the_spaces_machine() {
        use std::os::unix::fs::PermissionsExt;
        let home = Scratch::new("launch");
        let fake = |path: &Path, says: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("#!/bin/sh\necho {says} \"$@\"\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let installed = home.0.join("mac/leaf");
        let cargo = home.0.join(".cargo/bin/leaf");
        fake(&installed, "installed");
        fake(&cargo, "cargo");
        let said = |out: std::process::Output| String::from_utf8_lossy(&out.stdout).into_owned();
        // On the Mac that installed the mod, its leaf.
        let here = launch(&installed.to_string_lossy(), &home.0, "/usr/bin:/bin");
        assert_eq!(said(here), "installed --version\n");
        // On another machine that path isn't there; the leaf in ~/.cargo/bin is.
        let there = launch("/Users/someone/.cargo/bin/leaf", &home.0, "/usr/bin:/bin");
        assert_eq!(said(there), "cargo --version\n");
        // Without any leaf the pane explains, and waits (stdin is closed here).
        // A leaf installed system-wide on this computer would start instead.
        fs::remove_file(&cargo).unwrap();
        if ["/usr/local/bin/leaf", "/opt/homebrew/bin/leaf"]
            .iter()
            .all(|path| !Path::new(path).exists())
        {
            let none = launch("/Users/someone/.cargo/bin/leaf", &home.0, "/usr/bin:/bin");
            assert!(String::from_utf8_lossy(&none.stderr).contains("cargo install leaf-reader"));
        }
    }

    #[test]
    fn a_mod_from_before_the_launcher_still_names_its_leaf() {
        let old =
            r#"{"installed_by": "leaf", "palette": [{"args": {"argv": ["/opt/leaf", "review"]}}]}"#;
        assert_eq!(installed_bin(old), Some(PathBuf::from("/opt/leaf")));
    }

    #[test]
    fn every_cmd_clicked_file_is_offered_to_this_leaf_which_decides() {
        let script = link_js(Path::new("/opt/my \"leaf\"/leaf"));
        assert!(script.contains(r#"const LEAF = "/opt/my \"leaf\"/leaf";"#));
        assert!(!script.contains("__LEAF__"));
        let value: serde_json::Value =
            serde_json::from_str(&mod_json(Path::new("/opt/leaf"))).unwrap();
        assert_eq!(value["link_handlers"][0]["kind"], "file");
        let pattern = value["link_handlers"][0]["pattern"].as_str().unwrap();
        assert_eq!(pattern, LINKS);
        // Herdr searches with Rust's regex, so "." matches every path.
        assert_eq!(pattern, ".");
        // leaf, not the script, says which files it shows.
        assert!(script.contains(r#"["herdr", "reads", raw]"#));
        // The click looks for leaf as the palette does, starting with this
        // one, so a leaf that moved still answers.
        assert!(!script.contains("__FIND_LEAF__"));
        assert!(script.contains(&serde_json::to_string(FIND_LEAF).unwrap()));
        assert!(script.contains(r#"["-c", FIND_LEAF, "leaf", machine ? "" : LEAF, ...args]"#));
        assert!(FIND_LEAF.starts_with(find_leaf!()) && LAUNCH.starts_with(find_leaf!()));
        // A click opens a window unless this computer's leaf says "split";
        // the window falls back to the split when it can't start.
        assert!(script.contains(r#"asked(null, ["herdr", "click"])"#));
        assert!(script.contains(r#"let place = "window";"#));
        assert!(script.contains(r#"setShared("leaf.window", { argv, title"#));
        let main = with_leaf(MAIN_JS, Path::new("/opt/leaf"));
        assert!(main.contains(r#"run("terminal.keep", { terminal: p.terminal, place: "right" })"#));
        assert!(main.contains(
            r#"run("pane.split", { direction: "right", pane: window.pane, argv: window.argv })"#
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_click_finds_leaf_after_it_moved_and_passes_when_there_is_none() {
        use std::os::unix::fs::PermissionsExt;
        let home = Scratch::new("find");
        let bin = home.0.join("bin");
        let run = |path: &str| {
            Command::new("/bin/sh")
                .args([
                    "-c",
                    FIND_LEAF,
                    "leaf",
                    "/gone/leaf",
                    "herdr",
                    "reads",
                    "a b.md",
                ])
                .env("HOME", &home.0)
                .env("PATH", path)
                .stdin(Stdio::null())
                .output()
                .unwrap()
        };
        // A leaf installed system-wide here would be found instead.
        if ["/usr/local/bin/leaf", "/opt/homebrew/bin/leaf"]
            .iter()
            .all(|path| !Path::new(path).exists())
        {
            assert_eq!(run("/usr/bin:/bin").status.code(), Some(127));
        }
        fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("leaf");
        fs::write(&fake, "#!/bin/sh\necho moved \"$@\"\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let found = run(&format!("{}:/usr/bin:/bin", bin.display()));
        assert_eq!(
            String::from_utf8_lossy(&found.stdout),
            "moved herdr reads a b.md\n"
        );
    }

    #[test]
    fn links_to_this_computers_servers_open_in_the_browser_and_others_dont() {
        let rules = link_handlers(true);
        assert_eq!(rules[1]["kind"], "url");
        let local = regex::Regex::new(rules[1]["pattern"].as_str().unwrap()).unwrap();
        for url in [
            "http://localhost:3000",
            "http://localhost:5173/app?x=1",
            "https://127.0.0.1:8443/",
            "http://0.0.0.0:8000",
            "http://[::1]:4000/",
            "http://my-app.localhost:1355/docs",
            "http://localhost",
        ] {
            assert!(local.is_match(url), "{url}");
        }
        for url in [
            "https://example.com",
            "https://localhost.example.com/",
            "http://localhostx:3000",
            "ftp://localhost/",
        ] {
            assert!(!local.is_match(url), "{url}");
        }
        // Without the browser, only files.
        assert_eq!(link_handlers(false).as_array().unwrap().len(), 1);
        let script = link_js(Path::new("/opt/leaf"));
        assert!(script.contains(r#"setShared("leaf.window", { url: link.url })"#));
        let main = with_leaf(MAIN_JS, Path::new("/opt/leaf"));
        assert!(main.contains(r#"const LEAF = "/opt/leaf";"#));
        assert!(main.contains(r#"[LEAF, "browser"]"#));
    }

    #[test]
    fn install_writes_the_mod_and_uninstall_takes_only_leafs_files_away() {
        let home = Scratch::new("install");
        let bin = Path::new("/opt/leaf/bin/leaf");
        let said = install_in(&home.0, bin, |_| Ok(())).unwrap();
        assert!(said.contains("cmd+shift+p"));
        let dir = home.0.join("mods/leaf");
        assert_eq!(
            fs::read_to_string(dir.join("main.js")).unwrap(),
            with_leaf(MAIN_JS, bin)
        );
        assert_eq!(
            fs::read_to_string(dir.join("link.js")).unwrap(),
            link_js(bin)
        );
        assert_eq!(
            installed_bin(&fs::read_to_string(dir.join("mod.json")).unwrap()),
            Some(bin.to_path_buf())
        );
        let selection = home.0.join("mods/leaf-selection");
        assert_eq!(
            fs::read_to_string(selection.join("main.js")).unwrap(),
            SELECTION_JS
        );
        assert_eq!(
            installed_bin(&fs::read_to_string(selection.join("mod.json")).unwrap()),
            Some(bin.to_path_buf())
        );
        fs::write(selection.join("jsconfig.json"), "{}").unwrap();
        // Herdr's own files in the folder.
        fs::write(dir.join("gpui-kit.d.ts"), "").unwrap();
        fs::write(dir.join("jsconfig.json"), "{}").unwrap();
        fs::write(dir.join("notes.txt"), "mine").unwrap();
        uninstall_in(&home.0).unwrap();
        assert!(!dir.join("mod.json").exists());
        assert!(!dir.join("main.js").exists());
        assert!(!dir.join("link.js").exists());
        assert!(!dir.join("gpui-kit.d.ts").exists());
        assert!(!selection.exists());
        assert_eq!(fs::read_to_string(dir.join("notes.txt")).unwrap(), "mine");
        fs::remove_file(dir.join("notes.txt")).unwrap();
        install_in(&home.0, bin, |_| Ok(())).unwrap();
        fs::write(dir.join("jsconfig.json"), "{}").unwrap();
        uninstall_in(&home.0).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn a_mod_herdr_rejects_is_taken_back_out() {
        let home = Scratch::new("rejected");
        let failed = install_in(&home.0, Path::new("/opt/leaf"), |_| Err("bad".into()));
        assert!(failed.unwrap_err().contains("bad"));
        assert!(!home.0.join("mods/leaf").exists());
        assert!(!home.0.join("mods/leaf-selection").exists());
    }

    #[test]
    fn someone_elses_leaf_mod_is_left_alone() {
        let home = Scratch::new("theirs");
        let dir = home.0.join("mods/leaf");
        fs::create_dir_all(&dir).unwrap();
        let theirs = r#"{"place": "right"}"#;
        fs::write(dir.join("mod.json"), theirs).unwrap();
        assert!(install_in(&home.0, Path::new("/opt/leaf"), |_| Ok(())).is_err());
        assert!(uninstall_in(&home.0).is_err());
        assert_eq!(fs::read_to_string(dir.join("mod.json")).unwrap(), theirs);
    }

    #[test]
    fn install_needs_herdrs_folder() {
        let home = Scratch::new("missing");
        let missing = home.0.join("nope");
        let failed = install_in(&missing, Path::new("/opt/leaf"), |_| Ok(())).unwrap_err();
        assert!(failed.contains("leaf herdr install"));
        assert!(!missing.exists());
    }

    #[test]
    fn only_the_installed_leaf_refreshes_its_mod() {
        let home = Scratch::new("refresh");
        let bin = home.0.join("leaf");
        let other = home.0.join("other-leaf");
        fs::write(&bin, "").unwrap();
        fs::write(&other, "").unwrap();
        install_in(&home.0, &bin, |_| Ok(())).unwrap();
        let manifest = home.0.join("mods/leaf/mod.json");
        assert_eq!(refresh_in(&home.0, &bin), Ok(false));
        let stale = fs::read_to_string(&manifest)
            .unwrap()
            .replace("Leaf: Review Diff", "Leaf: Old Title");
        fs::write(&manifest, &stale).unwrap();
        assert_eq!(refresh_in(&home.0, &other), Ok(false));
        assert_eq!(fs::read_to_string(&manifest).unwrap(), stale);
        assert_eq!(refresh_in(&home.0, &bin), Ok(true));
        assert_eq!(fs::read_to_string(&manifest).unwrap(), mod_json(&bin));
        // A mod installed before Read Selection gets its folder.
        fs::remove_dir_all(home.0.join("mods/leaf-selection")).unwrap();
        assert_eq!(refresh_in(&home.0, &bin), Ok(true));
        assert!(home.0.join("mods/leaf-selection/mod.json").exists());
    }
}
