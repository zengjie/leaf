// leaf for the Herdr app: Cmd-clicking (Ctrl-clicking off macOS) a file path
// in a terminal reads it in leaf, in a pane to the right of that terminal:
// documents, pictures, source code and any other text. A whiteboard opens on
// the board, a patch in the diff viewer. Folders, binary files, and files on
// a machine without leaf keep Herdr's usual opener. On macOS a link to a
// server on this computer, such as http://localhost:3000, opens in
// `leaf browser` in a floating window; mod.json passes only those links here.
// `leaf herdr install` writes this file with the path of its leaf below.
import { exec, run, setShared } from "herdr";

const LEAF = "__LEAF__";

// On another machine leaf may be off the PATH: look where the palette
// actions look too.
const FIND_LEAF = `for leaf in "$(command -v leaf)" "$HOME/.cargo/bin/leaf" "$HOME/.local/bin/leaf" /usr/local/bin/leaf; do
  [ -n "$leaf" ] && [ -x "$leaf" ] && exec "$leaf" "$@"
done
exit 127`;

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
  // leaf decides what it can show and answers with its own path and the
  // file's, so this script keeps no list of formats or install folders.
  let found;
  try {
    const reads = machine
      ? await exec("/bin/sh", ["-c", FIND_LEAF, "leaf", ...args], { on: machine, timeout: 5000 })
      : await exec(LEAF, args, { timeout: 3000 });
    if (reads.code !== 0) return "pass";
    found = JSON.parse(reads.stdout);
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
  // A split of a pane runs on that pane's machine.
  if (source.pane) run("pane.split", { direction: "right", pane: source.pane, argv });
  else run("terminal.open", { argv, place: "right" });
  return "handled";
}
