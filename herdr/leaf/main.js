// leaf for the Herdr app. `leaf herdr install` writes this folder; its
// mod.json lists the Leaf actions in the command palette, each starting leaf
// in a pane beside the focused one. Herdr needs a view in every mod, so this
// one says where the actions are when the mod is opened on its own.
import { View, div } from "gpui-kit";
import { theme } from "herdr";

export default class Leaf extends View {
  render(_cx) {
    return div()
      .p(12)
      .text_size(13)
      .text_color(theme().muted)
      .child("Leaf's actions are in the command palette: press cmd+shift+p and type Leaf.");
  }
}
