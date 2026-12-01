// leaf for the Herdr app: Cmd-clicking (Ctrl-clicking off macOS) a document
// path in a terminal reads it in leaf, in a pane to the right of that
// terminal. A whiteboard opens on the board, a patch in the diff viewer.
// `leaf herdr install` writes this file with the path of its leaf below.
import { run } from "herdr";

const LEAF = "__LEAF__";

export function handleLink({ link, source }) {
  // Remote files have no local path, and leaf runs here.
  if (link.kind !== "file" || !link.path || source.machine) return "pass";
  const path = link.path;
  const lower = path.toLowerCase();
  let argv;
  if (lower.endsWith(".excalidraw")) argv = [LEAF, "board", path];
  else if (lower.endsWith(".diff") || lower.endsWith(".patch")) argv = [LEAF, "diff", "--patch", path];
  else argv = [LEAF, "open", path];
  if (source.pane) run("pane.split", { direction: "right", pane: source.pane, argv });
  else run("terminal.open", { argv, place: "right" });
  return "handled";
}
