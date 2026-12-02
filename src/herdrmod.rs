//! Installs leaf as a mod of the Herdr app: a `leaf` folder in Herdr's `mods`.
//! Its `mod.json` adds Leaf actions to the command palette, each starting
//! leaf in a pane beside the focused one, in that terminal's folder, and
//! `link.js` opens file paths Cmd-clicked in a terminal in leaf beside it.
//! Both work in spaces on other machines too, with the leaf installed there.
//! Reviews an agent asks for don't need the mod: they go through `host.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAIN_JS: &str = include_str!("../herdr/leaf/main.js");
const LINK_JS: &str = include_str!("../herdr/leaf/link.js");
/// Marks a `mods/leaf` folder as leaf's, so uninstall never removes someone
/// else's mod of the same name.
const MARK: &str = "leaf";

/// How a palette action starts leaf: `sh -c LAUNCH leaf <bin> <args…>`. The
/// action runs on the machine of the focused space, so the leaf that
/// installed the mod may not be there; then the leaf on that machine's PATH,
/// or in the usual install folders, starts instead. With none, the pane says
/// so and stays open until Enter.
const LAUNCH: &str = r#"bin=$1; shift
for leaf in "$bin" "$(command -v leaf)" "$HOME/.cargo/bin/leaf" "$HOME/.local/bin/leaf" /usr/local/bin/leaf /opt/homebrew/bin/leaf; do
  [ -n "$leaf" ] && [ -x "$leaf" ] && exec "$leaf" "$@"
done
echo "leaf: leaf isn't installed on $(uname -n), so this Leaf action can't start. Install it there with \`cargo install leaf-reader\`, then run the action again." >&2
printf 'Press Enter to close this pane.' >&2
read -r _
"#;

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
    let palette: Vec<serde_json::Value> = ACTIONS
        .iter()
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
    let value = serde_json::json!({
        "place": "none",
        "installed_by": MARK,
        "leaf": bin,
        "palette": palette,
        "link_handlers": [{ "kind": "file", "pattern": LINKS }],
    });
    let mut text = serde_json::to_string_pretty(&value).unwrap_or_default();
    text.push('\n');
    text
}

/// `link.js` for the leaf at `bin`.
fn link_js(bin: &Path) -> String {
    let quoted = serde_json::to_string(&bin.display().to_string()).unwrap_or_default();
    LINK_JS.replace("\"__LEAF__\"", &quoted)
}

/// Every file leaf writes into the mod folder, with its text.
fn files(bin: &Path) -> [(&'static str, String); 3] {
    [
        ("main.js", MAIN_JS.to_owned()),
        ("link.js", link_js(bin)),
        // Last, so a mod.json that's there means the scripts are too.
        ("mod.json", mod_json(bin)),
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
    let dir = home.join("mods").join("leaf");
    if let Ok(text) = fs::read_to_string(dir.join("mod.json"))
        && installed_bin(&text).is_none()
    {
        return Err(format!(
            "{} holds a mod leaf didn't write, so it was left alone. Move it, then run `leaf herdr install` again.",
            dir.display()
        ));
    }
    let next = files(bin);
    let before: Vec<Option<String>> = next
        .iter()
        .map(|(name, _)| fs::read_to_string(dir.join(name)).ok())
        .collect();
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(&dir)?;
        next.iter()
            .try_for_each(|(name, text)| fs::write(dir.join(name), text))
    };
    write().map_err(|e| format!("couldn't write {} ({e})", dir.display()))?;
    if let Err(said) = check(&dir) {
        // Put back what was there, so Herdr keeps loading the last good mod.
        for ((name, _), old) in next.iter().zip(&before) {
            let _ = match old {
                Some(text) => fs::write(dir.join(name), text),
                None => fs::remove_file(dir.join(name)),
            };
        }
        let _ = fs::remove_dir(&dir);
        return Err(format!(
            "Herdr didn't accept the Leaf mod, so nothing was changed. `herdr-app check` said: {said}"
        ));
    }
    Ok(format!(
        "Leaf is in the Herdr app's command palette. Press cmd+shift+p and type Leaf.\n  Leaf: Open Document… browses for a file and reads it in a pane beside you.\n  Leaf: Open Whiteboard starts a new whiteboard in the pane's folder.\n  Leaf: Review Diff, Review Staged Changes and Review This Branch open the diff viewer.\n  Leaf: Review Changes reviews the changes and sends the verdict to an agent in this space.\n  Leaf: Pull Requests & Issues lists the pull requests and issues that concern you.\nCmd-click a file path in a terminal to read it in leaf beside that terminal, source code included. Folders and binary files keep Herdr's usual opener.\nIn a space on another machine, the actions and Cmd-click start the leaf installed there.\nAn agent in Herdr can also run `leaf review` or `leaf plan` itself: the review opens beside it and comes back as its next message.\nThe mod is in {}.",
        dir.display()
    ))
}

/// `leaf herdr uninstall`.
pub fn uninstall() -> Result<String, String> {
    uninstall_in(&herdr_home()?)
}

fn uninstall_in(home: &Path) -> Result<String, String> {
    let dir = home.join("mods").join("leaf");
    let Ok(text) = fs::read_to_string(dir.join("mod.json")) else {
        return Ok("Leaf isn't in the Herdr app's command palette. Nothing was changed.".into());
    };
    if installed_bin(&text).is_none() {
        return Err(format!(
            "{} holds a mod leaf didn't write, so it was left alone.",
            dir.display()
        ));
    }
    // mod.json goes first, so a folder left half removed isn't a mod any more.
    // Only leaf's files go; anything else someone put there stays.
    for name in ["mod.json", "link.js", "main.js"] {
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
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == "jsconfig.json" || name.ends_with(".d.ts") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let _ = fs::remove_dir(&dir);
    Ok("Leaf is out of the Herdr app's command palette and terminal links.".into())
}

/// Brings an installed mod up to this leaf's own, as `plugin::refresh` does
/// for Rex. Only the leaf the mod starts does it, so a development build run
/// by hand leaves the installed mod alone. `true` when it changed.
pub fn refresh() -> Result<bool, String> {
    refresh_in(&herdr_home()?, &this_leaf()?)
}

fn refresh_in(home: &Path, this: &Path) -> Result<bool, String> {
    let dir = home.join("mods").join("leaf");
    let Ok(text) = fs::read_to_string(dir.join("mod.json")) else {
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
    let next = files(&bin);
    let current = |name: &str| fs::read_to_string(dir.join(name)).ok();
    if next
        .iter()
        .all(|(name, text)| current(name).as_deref() == Some(text.as_str()))
    {
        return Ok(false);
    }
    next.iter()
        .try_for_each(|(name, text)| fs::write(dir.join(name), text))
        .map_err(|e| format!("couldn't update {} ({e})", dir.display()))?;
    Ok(true)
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
    fn every_palette_action_opens_this_leaf_beside_the_focused_pane() {
        let text = mod_json(Path::new("/opt/my leaf/leaf"));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["place"], "none");
        let palette = value["palette"].as_array().unwrap();
        assert_eq!(palette.len(), ACTIONS.len());
        for entry in palette {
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
        assert!(script.contains("exec(LEAF, args"));
    }

    #[test]
    fn install_writes_the_mod_and_uninstall_takes_only_leafs_files_away() {
        let home = Scratch::new("install");
        let bin = Path::new("/opt/leaf/bin/leaf");
        let said = install_in(&home.0, bin, |_| Ok(())).unwrap();
        assert!(said.contains("cmd+shift+p"));
        let dir = home.0.join("mods/leaf");
        assert_eq!(fs::read_to_string(dir.join("main.js")).unwrap(), MAIN_JS);
        assert_eq!(
            fs::read_to_string(dir.join("link.js")).unwrap(),
            link_js(bin)
        );
        assert_eq!(
            installed_bin(&fs::read_to_string(dir.join("mod.json")).unwrap()),
            Some(bin.to_path_buf())
        );
        // Herdr's own files in the folder.
        fs::write(dir.join("gpui-kit.d.ts"), "").unwrap();
        fs::write(dir.join("jsconfig.json"), "{}").unwrap();
        fs::write(dir.join("notes.txt"), "mine").unwrap();
        uninstall_in(&home.0).unwrap();
        assert!(!dir.join("mod.json").exists());
        assert!(!dir.join("main.js").exists());
        assert!(!dir.join("link.js").exists());
        assert!(!dir.join("gpui-kit.d.ts").exists());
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
    }
}
