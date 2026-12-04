// leaf for the Herdr app. `leaf herdr install` writes this folder; its
// mod.json lists the Leaf actions in the command palette, each starting leaf
// in a pane beside the focused one.
//
// This view does three jobs, told apart by its props:
//
// - Opened with `mod.open` (props carry `overlay`), it starts leaf in a
//   floating window over the panes and closes itself. What to show comes
//   from shared "leaf.window": `{ url }` for a link to a server on this
//   computer, which link.js sets when one is Cmd-clicked, or `{ file }`
//   for a selection the leaf-selection mod saved. With neither, as from the
//   palette, it opens `leaf browser` on its start page.
// - With `bar`, it's that window's title bar: drag it to move the window,
//   and × ends that leaf, which closes the window.
// - Opened any other way, it says where the actions are.
import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { closeOverlay, hc, home, notify, openOverlay, props, run, setShared, shared, terminals, theme } from "herdr";

const LEAF = "__LEAF__";

export default class Leaf extends View {
  init(_props, cx) {
    const p = props() || {};
    if (p.bar || !p.overlay) return;
    cx.spawn(async (cx) => {
      try {
        await openWindow();
      } finally {
        closeOverlay(p.overlay);
      }
      cx.notify();
    });
  }

  render(_cx) {
    const p = props() || {};
    if (p.overlay && !p.bar) return div();
    if (p.bar) {
      return h_flex()
        .w_full()
        .h(28)
        .px(10)
        .items_center()
        .justify_between()
        .text_size(12)
        .text_color(theme().muted)
        .child(p.title || "leaf")
        .child(
          div()
            .id("close")
            .px(6)
            .cursor_pointer()
            .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
            .on_click((_e, _cx) => run("terminal.kill", { terminal: p.terminal }))
            .child("×"),
        );
    }
    return div()
      .p(12)
      .text_size(13)
      .text_color(theme().muted)
      .child("Leaf's actions are in the command palette: press cmd+shift+p and type Leaf.");
  }
}

async function openWindow() {
  const asked = shared("leaf.window") || {};
  setShared("leaf.window", null);
  let window;
  if (typeof asked.file === "string") {
    window = { key: "leaf-reader", title: "leaf: selection", argv: [LEAF, "open", asked.file] };
  } else {
    const argv = [LEAF, "browser"];
    if (typeof asked.url === "string" && asked.url) argv.push(asked.url);
    window = { key: "leaf-browser", title: "leaf browser", argv };
  }
  // Each window has a name: Herdr remembers where it was dropped, and
  // opening it again replaces the open one in its place. The leaf it showed
  // goes with it.
  const kept = `${window.key}.terminal`;
  const old = shared(kept);
  if (old && terminals().some((t) => t.address === old)) {
    run("terminal.kill", { terminal: old });
  }
  // A terminal of this computer's core with no pane: only the window shows it.
  const started = await hc(["run", "--bg", "--json", "--no-parent", "--cwd", home(), ...window.argv]);
  let terminal = null;
  try {
    terminal = JSON.parse(started.stdout).address;
  } catch {}
  if (!terminal) {
    notify({ title: "leaf didn't start", body: (started.stderr || started.stdout).trim(), level: "error" });
    return;
  }
  setShared(kept, terminal);
  openOverlay({
    kind: "window",
    key: window.key,
    width: 0.6,
    height: 0.75,
    layout: {
      type: "column",
      children: [
        { type: "block", size: { px: 28 }, content: { mod: "leaf", props: { bar: true, terminal, title: window.title } } },
        { type: "block", content: { terminal } },
      ],
    },
  });
}
