// leaf for the Herdr app: Cmd-clicking (Ctrl-clicking off macOS) a file path
// in a terminal reads it in leaf, in a pane to the right of that terminal:
// documents, pictures, source code and any other text. A whiteboard opens on
// the board, a patch in the diff viewer. Folders, binary files and files on
// other machines keep Herdr's usual opener.
// `leaf herdr install` writes this file with the path of its leaf below.
import { exec, run } from "herdr";

const LEAF = "__LEAF__";

export async function handleLink({ link, source }) {
  // Remote files have no local path, and leaf runs here.
  if (link.kind !== "file" || !link.path || source.machine) return "pass";
  const path = link.path;
  // leaf decides what it can show, so this file doesn't keep its own list.
  let reads;
  try {
    reads = await exec(LEAF, ["herdr", "reads", path], { timeout: 3000 });
  } catch {
    return "pass";
  }
  if (reads.code !== 0) return "pass";
  const lower = path.toLowerCase();
  let argv;
  if (lower.endsWith(".excalidraw")) argv = [LEAF, "board", path];
  else if (lower.endsWith(".diff") || lower.endsWith(".patch")) argv = [LEAF, "diff", "--patch", path];
  else argv = [LEAF, "open", path];
  if (source.pane) run("pane.split", { direction: "right", pane: source.pane, argv });
  else run("terminal.open", { argv, place: "right" });
  return "handled";
}
