// leaf for the Herdr app: Leaf: Read Selection. The palette opens this mod
// with `mod.open`. It reads the text selected in the focused terminal, such
// as an agent's answer in Markdown, saves it in leaf's cache folder, and asks
// the leaf mod to read it in a floating window. The window's leaf runs on
// this computer, so a selection in a space on another machine works too.
import { View, div } from "gpui-kit";
import { closeOverlay, exec, focused, notify, props, run, setShared, terminalRows } from "herdr";

// Saves the text in $1 in leaf's cache folder and prints the file's path.
// A shell does it because a mod may write files only in the folders its
// manifest names, and this one is in a different place on each system.
const SAVE = `case "$(uname)" in
  Darwin) dir="$HOME/Library/Caches/leaf" ;;
  *) dir="\${XDG_CACHE_HOME:-$HOME/.cache}/leaf" ;;
esac
mkdir -p "$dir" && printf '%s' "$1" > "$dir/herdr-selection.md" && printf '%s' "$dir/herdr-selection.md"`;

export default class LeafSelection extends View {
  init(_props, cx) {
    const p = props() || {};
    if (!p.overlay) return;
    cx.spawn(async (cx) => {
      try {
        await readSelection();
      } finally {
        closeOverlay(p.overlay);
      }
      cx.notify();
    });
  }

  render(_cx) {
    return div();
  }
}

async function readSelection() {
  const now = focused();
  const text = now?.terminal && now.selection ? selected(now.terminal, now.selection) : "";
  if (!text.trim()) {
    notify({
      title: "Nothing is selected",
      body: "Select text in a terminal, then choose Leaf: Read Selection again.",
      level: "info",
    });
    return;
  }
  const saved = await exec("/bin/sh", ["-c", SAVE, "sh", text]);
  const file = saved.stdout.trim();
  if (saved.code !== 0 || !file) {
    notify({ title: "The selection couldn't be saved", body: saved.stderr.trim(), level: "error" });
    return;
  }
  setShared("leaf.window", { file });
  run("mod.open", { name: "leaf" });
}

// The selection's text, as copying it gives: rows that wrap join up, and the
// first and last rows start and end at the selection's columns.
function selected(terminal, { start, end }) {
  const [from, to] = before(start, end) ? [start, end] : [end, start];
  const lines = [];
  let line = "";
  for (let row = from.row; row <= to.row; row += 128) {
    const read = terminalRows(terminal, row, Math.min(128, to.row - row + 1));
    if (!read) return "";
    read.rows.forEach((r, i) => {
      const at = row + i;
      let col = 0;
      for (const cell of r.cells) {
        const inside = (at > from.row || col >= from.col) && (at < to.row || col <= to.col);
        if (inside) line += cell.text || " ";
        col += cell.wide ? 2 : 1;
      }
      if (!r.wrapped || at === to.row) {
        lines.push(line.trimEnd());
        line = "";
      }
    });
  }
  return lines.join("\n") + "\n";
}

function before(a, b) {
  return a.row < b.row || (a.row === b.row && a.col <= b.col);
}
