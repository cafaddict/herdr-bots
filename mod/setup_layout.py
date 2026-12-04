#!/usr/bin/env python3
"""Puts Bots into Herdr's window. Run by install.sh; safe to run again.

Herdr's own layouts and mods are read-only (replaced on every start), so this works on copies:

* layouts/main-bots.json  a copy of `main` (made with `herdr-app do layout.clone` beforehand)
  - sidebar: a Bots list above Agents            (block `bots`, mod bots {sidebar: true})
  - right panel: a bot's chat beside Files/Changes (block `bots-chat`, mod bots {chat: true})
  - title bar: a "Bots" button next to Files and Changes (block `tabs`, see below)
* the title bar, by the mod the layout's `tabs` block names:
  - Herdr's own (`tabs`, or `sheet-tabs` from Herdr 0.1.19), or this script's earlier copy of
    it (`tabs-bots`, `sheet-tabs-bots`): a fresh copy of Herdr's current mod on every run, with
    the button. Re-copying keeps it in step with Herdr updates.
  - any other copy (one you or another tool made): that mod, with the button added in place,
    unless it has it already.

Usage: setup_layout.py <herdr app home> [layout]   (layout: default main-bots; any layout of
yours, such as one you already customised, gets the same three changes)
"""

from __future__ import annotations

import json
import re
import shutil
import sys
from pathlib import Path

PANEL = "bots-chat"
SHIPPED = ("tabs", "sheet-tabs")
COPY_SUFFIX = "-bots"
MARK = f'panelButton("{PANEL}"'

# The title bar restores each space's side panel on a switch, but only one in its `enabled`
# list: Herdr's own list, or a copy's that adds panels after it.
ENABLED_BASE = 'shared("workspace.panels") ?? ["files", "changes"]'
ENABLED = re.compile(r'const enabled = (?:' + re.escape(ENABLED_BASE) + r'|\[\.\.\.\(' + re.escape(ENABLED_BASE)
                     + r'\)((?:, "[\w-]+")*)\]);')

# Herdr's classic title bar (`tabs`, to 0.1.18): the button always shows, after Changes.
CLASSIC_ANCHOR = ('.when(enabled.includes("changes"), '
                  'el => el.child(panelButton("changes", "Changes", "mods/changes/changes.svg")))')
CLASSIC_BUTTON = f'.child(panelButton("{PANEL}", "Bots", "mods/bots/bots.svg"))'
# Herdr's sheet title bar (`sheet-tabs`, 0.1.19 on): the panel buttons lose their labels, then go,
# when the row gets narrow, and the room kept for them counts each one, with its label and as
# an icon (Files 64, Changes 86; 32). The Bots button does the same.
SHEET_ANCHOR = ('.when(panelIcons && enabled.includes("changes"), '
                'el => el.child(panelButton("changes", "Changes", "mods/changes/changes.svg")))')
SHEET_BUTTON = f'.when(panelIcons, el => el.child(panelButton("{PANEL}", "Bots", "mods/bots/bots.svg")))'
PANEL_WIDTHS = re.compile(r"^(\s*const panelWidths = )(.+);$", re.M)
ICON_WIDTHS = re.compile(r"^(\s*const iconWidths = )(.+);$", re.M)
LABEL_PX, ICON_PX = 64, 32
# A title bar copy can gather its panel buttons into one button with a menu (the button's id is
# "panel-menu"). The menu lists the panels of `enabled` the layout has, the bot chat among them,
# so that title bar needs no Bots button of its own.
MENU_MARK = 'id("panel-menu")'


def note(message: str) -> None:
    print(f"note: {message}", file=sys.stderr)


def find(node, id_):
    if isinstance(node, dict):
        if node.get("id") == id_:
            return node
        for child in node.get("children", []):
            hit = find(child, id_)
            if hit:
                return hit
    return None


def mod_of(node):
    content = node.get("content") if isinstance(node, dict) else None
    return content.get("mod") if isinstance(content, dict) else None


def add_button(source: str):
    """(source, "added" | "already" | "missing"): the Bots button right after Changes, or "already"
    when the title bar has it or lists the panels in one menu."""
    if MARK in source or MENU_MARK in source:
        return source, "already"
    # The sheet anchor first: the classic button is part of the sheet one.
    if source.count(SHEET_ANCHOR) == 1:
        if len(PANEL_WIDTHS.findall(source)) != 1 or len(ICON_WIDTHS.findall(source)) != 1:
            return source, "missing"
        source = PANEL_WIDTHS.sub(lambda m: f"{m.group(1)}{m.group(2)} + {LABEL_PX};", source)
        source = ICON_WIDTHS.sub(lambda m: f"{m.group(1)}{m.group(2)} + {ICON_PX};", source)
        return source.replace(SHEET_ANCHOR, f"{SHEET_ANCHOR}\n      {SHEET_BUTTON}"), "added"
    if source.count(CLASSIC_ANCHOR) == 1:
        return source.replace(CLASSIC_ANCHOR, f"{CLASSIC_ANCHOR}\n      {CLASSIC_BUTTON}"), "added"
    return source, "missing"


def remember_panel(source: str):
    """(source, "added" | "already" | "missing"): the bot chat among the panels a space switch restores."""
    found = list(ENABLED.finditer(source))
    if len(found) != 1:
        return source, "missing"
    match = found[0]
    extra = re.findall(r'"([\w-]+)"', match.group(1) or "")
    if PANEL in extra:
        return source, "already"
    listed = ", ".join(json.dumps(p) for p in [*extra, PANEL])
    return source[:match.start()] + f"const enabled = [...({ENABLED_BASE}), {listed}];" + source[match.end():], "added"


def patch_title_bar(source: str):
    """(source, changed) with the button and the panel memory, or (None, False) when the title bar
    has no place for them (Herdr changed it): then nothing is changed."""
    source, button = add_button(source)
    source, memory = remember_panel(source)
    if "missing" in (button, memory):
        return None, False
    return source, "added" in (button, memory)


def rename_self(source: str, stock: str, copy_name: str) -> str:
    """A mod's source as a copy named `copy_name`: what names the mod itself (an overlay it opens,
    its own files under mods/<stock>/) names the copy, as `herdr-app do mod.clone` does."""
    return (source.replace(f'mod: "{stock}"', f'mod: "{copy_name}"')
            .replace(f"mods/{stock}/", f"mods/{copy_name}/"))


def make_copy(app: Path, stock: str) -> str | None:
    """A fresh `<stock>-bots` copy of Herdr's title bar with the button; its name, or None."""
    src, copy_name = app / "mods" / stock, stock + COPY_SUFFIX
    dst = app / "mods" / copy_name
    if not (src / "main.js").exists():
        note(f"Herdr's {stock} mod is not in {src.parent}; the Bots button was not added")
        return None
    source, _ = patch_title_bar((src / "main.js").read_text(encoding="utf-8"))
    if source is None:
        note(f"Herdr's {stock} mod changed shape; the Bots button was not added")
        return None
    dst.mkdir(exist_ok=True)
    for f in src.iterdir():
        if not f.is_file() or f.name == "main.js":
            continue
        if f.suffix == ".js":
            (dst / f.name).write_text(rename_self(f.read_text(encoding="utf-8"), stock, copy_name), encoding="utf-8")
        else:
            shutil.copy2(f, dst / f.name)
    header = (f"// Copied from Herdr's `{stock}` by herdr-bots install.sh (adds the Bots panel button). "
              "Re-copied on every install.\n")
    (dst / "main.js").write_text(header + rename_self(source, stock, copy_name), encoding="utf-8")
    return copy_name


def patch_in_place(app: Path, mod: str) -> None:
    """Adds the button to another copy of the title bar, which its maker keeps up to date."""
    main = app / "mods" / mod / "main.js"
    if not main.exists():
        note(f"the layout's title bar mod {mod} is not in {main.parent.parent}; the Bots button was not added")
        return
    source, changed = patch_title_bar(main.read_text(encoding="utf-8"))
    if source is None:
        note(f"mods/{mod} has no place for the Bots button; add it by hand")
    elif changed:
        main.write_text(source, encoding="utf-8")
        print(f"added the Bots button to mods/{mod}")


def setup_title_bar(app: Path, mod) -> str | None:
    """The mod the layout's `tabs` block should name now, or None to leave the block as it is."""
    if mod is None:
        return None
    stock = mod[:-len(COPY_SUFFIX)] if mod.endswith(COPY_SUFFIX) else mod
    if stock in SHIPPED:
        return make_copy(app, stock)
    patch_in_place(app, mod)
    return None


def drop_stray_tabs(node, copy_name) -> int:
    """Removes title-bar copies Herdr docked on its own. The first time Herdr sees a new title bar
    copy (mods/tabs-bots) it can dock it into the shown layout (a 320 px column at the window's
    edge), separately from this script. Only the block with id `tabs` should hold it."""
    removed = 0
    if isinstance(node, dict) and isinstance(node.get("children"), list):
        keep = []
        for child in node["children"]:
            if mod_of(child) == copy_name and child.get("id") != "tabs":
                removed += 1
                continue
            removed += drop_stray_tabs(child, copy_name)
            keep.append(child)
        node["children"] = keep
    return removed


def patch_layout(doc: dict, title_bar) -> None:
    """The bots blocks, and the `tabs` block naming `title_bar` (None: left as it is)."""
    root = doc.get("root", doc)
    if title_bar and drop_stray_tabs(root, title_bar):
        print(f"removed a stray {title_bar} block Herdr had docked")

    lists = find(root, "sidebar-lists")
    if lists is not None and not find(lists, "bots"):
        ids = [c.get("id") for c in lists["children"]]
        at = ids.index("agents") if "agents" in ids else len(ids)
        lists["children"].insert(at, {"id": "bots", "type": "block", "size": {"px": 160}, "min": 60,
                                      "content": {"mod": "bots", "props": {"sidebar": True}}})

    body = find(root, "panel-body")
    if body is not None and not find(body, PANEL):
        body["children"].append({"id": PANEL, "type": "block", "content": {"mod": "bots", "props": {"chat": True}}})

    tabs = find(root, "tabs")
    if tabs is not None and title_bar:
        tabs.setdefault("content", {})["mod"] = title_bar

    if lists is None or body is None or tabs is None:
        note("the layout lacks sidebar-lists/panel-body/tabs; add the bots blocks by hand")


def main() -> None:
    app = Path(sys.argv[1]).expanduser()
    layout = sys.argv[2] if len(sys.argv) > 2 else "main-bots"
    path = app / "layouts" / f"{layout}.json"
    doc = json.loads(path.read_text(encoding="utf-8"))
    tabs = find(doc.get("root", doc), "tabs")
    patch_layout(doc, setup_title_bar(app, mod_of(tabs)))
    path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
