// leaf for the Herdr app: Cmd-clicking (Ctrl-clicking off macOS) a file path
// in a terminal reads it in leaf, in a window floating over the panes, whose
// bar moves it into a pane to the right of that terminal. With
// `[herdr] click = "split"` in leaf's config.toml it opens in that pane
// straight away. leaf shows documents, pictures, source code and any other
// text. A whiteboard opens on
// the board, a patch in the diff viewer. Folders, binary files, and files on
// a machine without leaf keep Herdr's usual opener. On macOS a link to a
// server on this computer, such as http://localhost:3000, opens in
// `leaf browser` in a floating window; mod.json passes only those links here.
// `leaf herdr install` writes this file with the path of its leaf below.
import { exec, run, setShared } from "herdr";

const LEAF = "__LEAF__";

// The shell that runs its first argument, or when that's empty or gone the
// leaf on the PATH or in the usual install folders, where the palette
// actions look too. `leaf herdr install` writes it here.
const FIND_LEAF = "__FIND_LEAF__";

export async function handleLink({ link, source }) {
  if (link.kind === "url") {
    // localhost in a space on another machine is that machine's server,
    // which this computer's browser can't reach.
    if (source.machine) return "pass";
    // main.js opens the page in leaf's browser window, over the panes.
    setShared("leaf.window", { url: link.url });
    run("mod.open", { name: "leaf" });
    return "handled";
  }
  if (link.kind !== "file") return "pass";
  // Herdr resolves paths on this computer. On another machine `link.path` is
  // null, and the leaf there resolves the text as written from the
  // terminal's folder.
  const machine = source.machine;
  const raw = machine ? link.raw : link.path;
  if (!raw) return "pass";
  const args = ["herdr", "reads", raw];
  if (machine && source.cwd) args.push("--from", source.cwd);
  // The leaf that wrote this file may have moved since. On another
  // machine it isn't there at all.
  const asked = (machine, args) =>
    exec("/bin/sh", ["-c", FIND_LEAF, "leaf", machine ? "" : LEAF, ...args],
      machine ? { on: machine, timeout: 5000 } : { timeout: 3000 });
  let found;
  let place = "window";
  try {
    // leaf decides what it can show and answers with its own path and the
    // file's, so this script keeps no list of formats or install folders.
    // The leaf on this computer says where a click opens, whatever machine
    // the file is on.
    const [reads, click] = await Promise.all([
      asked(machine, args),
      asked(null, ["herdr", "click"]).catch(() => null),
    ]);
    if (reads.code !== 0) return "pass";
    found = JSON.parse(reads.stdout);
    // An older leaf here doesn't know `herdr click`.
    if (click && click.code === 0 && click.stdout.trim() === "split") place = "split";
  } catch {
    // No leaf on that machine, an older leaf, or the machine didn't answer.
    return "pass";
  }
  const { leaf, path } = found;
  const lower = path.toLowerCase();
  let argv;
  if (lower.endsWith(".excalidraw")) argv = [leaf, "board", path];
  else if (lower.endsWith(".diff") || lower.endsWith(".patch")) argv = [leaf, "diff", "--patch", path];
  else argv = [leaf, "open", path];
  if (place === "window") {
    // main.js starts it on the file's machine, in a window it names after
    // the file. Should that fail, it splits the pane as below.
    const name = path.split("/").pop() || path;
    setShared("leaf.window", { argv, title: `leaf: ${name}`, machine, cwd: source.cwd, pane: source.pane });
    run("mod.open", { name: "leaf" });
    return "handled";
  }
  // A split of a pane runs on that pane's machine.
  if (source.pane) run("pane.split", { direction: "right", pane: source.pane, argv });
  else run("terminal.open", { argv, place: "right" });
  return "handled";
}
