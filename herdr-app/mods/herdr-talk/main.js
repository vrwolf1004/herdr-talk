// herdr-app view for herdr-talk: open the chat pane, show or hide the chat block in the dock.
// Runs the Python edition from this repo (python/src/extend/talk.py), same as the plugin's actions.
// Look copied from gui/src/extend/theme.rs (Green, the GUI's default): square corners, 1px borders, flat, Galmuri11.

import { View, div, svg } from "gpui-kit";
import { exec, props, closeOverlay, openOverlay } from "herdr";

const ROOT = "C:/work/app/herdr-talk";
const TALK = ROOT + "/python/src/extend/talk.py";
const PY = ["-X", "utf8", TALK];
const HC = "C:/Users/user/AppData/Local/Programs/herdr-core/hc.exe";
const CHAT = "herdr-talk-chat"; // terminal name and window key: one chat at a time
// Ctrl+Q asks before closing this window; the shipped confirm mod runs the close on Enter.
const askClose = () => openOverlay({ mod: "confirm", kind: "dialog", props: { title: "Close this window?", detail: "Enter closes it. Esc keeps it open.", command: { name: "overlay.close", args: { id: props().overlay } } } });

// Colors of palette(Choice::Green) in gui/src/extend/theme.rs.
const C = {
  background: "#050a08", panel: "#0a140f", border: "#417d55", text: "#b4dcbe", muted: "#526b59",
  accent: "#46ff82", accentDark: "#417d55", danger: "#ff5555",
};
// Galmuri11 is the GUI's main font (install_korean_font); the host needs it installed to draw it.
const FONT = "Galmuri11";

// A chat terminal is reusable only when it is live, has not exited (exit_code null), and runs this repo's talk.py now.
// The dock-grid mod's openTalkChat should apply the same rule (its change is pending, owned by dev5).
function reusable(t) {
  if (!t || t.state !== "live" || t.exit_code !== null) return false;
  return Array.isArray(t.argv) && t.argv.some((a) => String(a).replace(/\\/g, "/") === TALK);
}

// Runs a talk.py subcommand in the background and reports the first line of its output or error.
function talk(cmd, cx, label) {
  this.status = label + "…";
  cx.notify();
  cx.spawn(async (cx) => {
    const r = await exec("python", [...PY, cmd], { timeout: 15000 }).catch((e) => ({ stderr: String(e) }));
    const err = (r.stderr ?? "").trim();
    this.status = err ? "error: " + err.split("\n")[0] : label + " done";
    cx.notify();
  });
}

export default class TalkView extends View {
  init(_props, cx) {
    this.handle = cx.focus_handle();
    this.status = "ready";
    this.openChat(cx); // straight to the chat window; this card closes itself
  }

  // The chat runs in a background terminal and shows as a draggable window. The terminal is reused only when it is
  // reusable(); otherwise it is ended, removed and started again.
  openChat(cx) {
    this.status = "opening chat…";
    cx.notify();
    cx.spawn(async (cx) => {
      const got = await exec(HC, ["get", CHAT, "--json"], { timeout: 15000 }).catch(() => ({ stdout: "" }));
      let id = null;
      let old = null;
      try { old = JSON.parse(got.stdout); } catch { /* no terminal with that name */ }
      if (reusable(old)) {
        id = old.address;
      } else if (old && old.address) {
        // an exited terminal, or one that runs an old talk.py path: its window would stay empty
        await exec(HC, ["kill", CHAT], { timeout: 15000 }).catch(() => null);
        await exec(HC, ["rm", CHAT], { timeout: 15000 }).catch(() => null);
      }
      if (!id) {
        const r = await exec(HC, ["run", "--bg", "--json", "--name", CHAT, "--no-parent", "--cwd", ROOT, "python", ...PY, "run"], { timeout: 30000 })
          .catch((e) => ({ code: 1, stdout: "", stderr: String(e) }));
        try { id = JSON.parse(r.stdout).address; } catch { id = null; }
        if (!id) { this.status = "error: " + ((r.stderr || r.stdout || "hc run failed").trim().split("\n")[0]); return cx.notify(); }
      }
      openOverlay({ kind: "window", key: "herdr-talk-chat", layout: { id: "root", type: "column", children: [
          { id: "bar", type: "block", size: { px: 26 }, window_drag: true, content: { mod: "talk-bar" } },
          { id: "chat", type: "block", content: { terminal: id } },
        ] }, width: 640, height: 420 });
      closeOverlay(props().overlay);
    });
  }

  render(cx) {
    // Buttons: 1px border, flat, no rounding, like the GUI's egui widgets (inactive = panel fill, hover = border fill).
    const btn = (id, label, onClick) => div().id(id).h(34).px(12).flex().items_center()
      .border(1).border_color(C.border).bg(C.panel).text_color(C.text).text_size(13).font_family(FONT)
      .on_click(onClick).child(label);
    const row = (...children) => div().flex().flex_row().gap(8).children(children);
    const card = div()
      .id("herdr-talk").track_focus(this.handle)
      .on_key_down((e) => { if (e.keystroke === "ctrl-q") askClose(); })
      .w(360).h(210).flex_none().p(12).gap(12).bg(C.background).border(1).border_color(C.border)
      .text_color(C.text).text_size(13).font_family(FONT)
      .flex().flex_col()
      .child(div().flex().flex_row().items_center().gap(8)
        .child(svg("mods/herdr-talk/talk.svg").size(18).text_color(C.accent))
        .child(div().font_bold().text_color(C.accent).child("▣ HERDR-TALK")))
      .child(div().text_color(C.muted).text_size(12).truncate().child(this.status))
      .child(row(
        btn("herdr-talk-open", "Open chat", (_e, cx) => this.openChat(cx)),
        btn("herdr-talk-dock-start", "Show in dock", (_e, cx) => talk.call(this, "dock-start", cx, "dock")),
        btn("herdr-talk-dock-stop", "Hide from dock", (_e, cx) => talk.call(this, "dock-stop", cx, "dock hidden"))));
    return div().size_full().flex().items_center().justify_center().bg(C.background).child(card);
  }
}
