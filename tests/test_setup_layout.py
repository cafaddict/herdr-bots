"""mod/setup_layout.py against Herdr 0.1.20's layout and title bar (tests/fixtures, see NOTICE).

Run: python3 -m unittest discover -s tests
"""

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"
SCRIPT = HERE.parent / "mod" / "setup_layout.py"
sys.path.insert(0, str(SCRIPT.parent))
import setup_layout as S  # noqa: E402

# The lines the classic title bar (Herdr's `tabs`, to 0.1.18) has around its panel buttons.
CLASSIC_MAIN = (
    "export default class Tabs {\n"
    "  render() {\n"
    f"    const enabled = {S.ENABLED_BASE};\n"
    "    return h_flex()\n"
    '      .when(enabled.includes("files"), el => el.child(panelButton("files", "Files", "mods/files/file.svg")))\n'
    f"      {S.CLASSIC_ANCHOR};\n"
    "  }\n"
    "}\n"
)


class SetupLayout(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.app = Path(tmp.name)
        self.stock = self.app / "mods" / "sheet-tabs"
        self.stock.mkdir(parents=True)
        shutil.copy(FIXTURES / "sheet-tabs-main.js", self.stock / "main.js")
        (self.stock / "sidebar.js").write_text("export const SIDEBAR = { id: \"sidebar\" };\n")
        (self.stock / "foot-left.svg").write_text("<svg/>")
        (self.stock / "mod.json").write_text('{ "place": "none", "title": "Sheet tabs" }\n')
        (self.app / "layouts").mkdir()
        self.layout = self.app / "layouts" / "main-bots.json"
        self.write_layout(json.loads((FIXTURES / "main.json").read_text()))

    def write_layout(self, doc):
        self.layout.write_text(json.dumps(doc, indent=2) + "\n")

    def doc(self):
        return json.loads(self.layout.read_text())

    def run_script(self):
        proc = subprocess.run([sys.executable, str(SCRIPT), str(self.app), "main-bots"],
                              capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stderr

    def set_title_bar(self, mod):
        doc = self.doc()
        S.find(doc, "tabs")["content"]["mod"] = mod
        self.write_layout(doc)

    def files(self):
        return {f.relative_to(self.app).as_posix(): f.read_bytes() for f in self.app.rglob("*") if f.is_file()}

    def test_herdrs_sheet_title_bar_is_copied_with_the_button(self):
        self.assertEqual(self.run_script(), "")
        main = (self.app / "mods" / "sheet-tabs-bots" / "main.js").read_text()
        self.assertTrue(main.startswith("// Copied from Herdr's `sheet-tabs` by herdr-bots install.sh"))
        self.assertIn(f"{S.SHEET_ANCHOR}\n      {S.SHEET_BUTTON}", main)
        self.assertIn(f'const enabled = [...({S.ENABLED_BASE}), "bots-chat"];', main)
        self.assertIn("mods/sheet-tabs-bots/foot-${side}.svg", main)
        self.assertIn("mods/tabs/win-${name}.svg", main)
        self.assertEqual((self.app / "mods" / "sheet-tabs-bots" / "foot-left.svg").read_text(), "<svg/>")
        doc = self.doc()
        self.assertEqual(S.mod_of(S.find(doc, "tabs")), "sheet-tabs-bots")
        self.assertEqual([c["id"] for c in S.find(doc, "sidebar-lists")["children"]], ["spaces", "bots", "agents"])
        self.assertEqual(S.find(doc, "bots-chat")["content"], {"mod": "bots", "props": {"chat": True}})

    @unittest.skipUnless(shutil.which("node"), "needs node")
    def test_the_button_counts_in_the_room_kept_for_panel_buttons(self):
        self.run_script()
        main = (self.app / "mods" / "sheet-tabs-bots" / "main.js").read_text()
        lines = [m.group(0) for m in (S.PANEL_WIDTHS.search(main), S.ICON_WIDTHS.search(main))]
        script = ('const enabled = ["files", "changes", "bots-chat"];\n' + "\n".join(lines)
                  + "\nconsole.log(JSON.stringify([panelWidths, iconWidths]));")
        out = subprocess.run(["node", "-e", script], capture_output=True, text=True, check=True).stdout
        self.assertEqual(json.loads(out), [64 + 86 + 64, 3 * 32])
        copy = self.app / "mods" / "sheet-tabs-bots" / "main.mjs"
        copy.write_text(main)
        proc = subprocess.run(["node", "--check", str(copy)], capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_running_again_changes_nothing(self):
        self.run_script()
        before = self.files()
        self.run_script()
        self.assertEqual(self.files(), before)

    def test_its_own_earlier_copy_is_made_again_from_herdrs(self):
        self.run_script()
        stale = self.app / "mods" / "sheet-tabs-bots" / "main.js"
        stale.write_text("// an old copy\n")
        self.run_script()
        self.assertIn(S.SHEET_BUTTON, stale.read_text())
        self.assertEqual(S.mod_of(S.find(self.doc(), "tabs")), "sheet-tabs-bots")

    def test_another_copy_gets_the_button_in_place_once(self):
        theirs = self.app / "mods" / "sheet-tabs-mine"
        shutil.copytree(self.stock, theirs)
        self.set_title_bar("sheet-tabs-mine")
        self.assertEqual(self.run_script(), "")
        main = (theirs / "main.js").read_text()
        self.assertEqual(main.count(S.MARK), 1)
        self.assertIn(f'[...({S.ENABLED_BASE}), "bots-chat"];', main)
        self.assertFalse((self.app / "mods" / "sheet-tabs-bots").exists())
        self.assertEqual(S.mod_of(S.find(self.doc(), "tabs")), "sheet-tabs-mine")
        before = self.files()
        self.run_script()
        self.assertEqual(self.files(), before)

    def test_another_copys_own_buttons_and_panels_stay(self):
        theirs = self.app / "mods" / "sheet-tabs-mine"
        shutil.copytree(self.stock, theirs)
        source = (theirs / "main.js").read_text().replace(
            f"const enabled = {S.ENABLED_BASE};", f'const enabled = [...({S.ENABLED_BASE}), "notes"];')
        source, _ = S.add_button(source)
        (theirs / "main.js").write_text(source)
        self.set_title_bar("sheet-tabs-mine")
        self.run_script()
        main = (theirs / "main.js").read_text()
        self.assertEqual(main.count(S.MARK), 1)
        self.assertEqual(main.count(f"+ {S.LABEL_PX};"), 1)
        self.assertIn('"notes", "bots-chat"];', main)

    def test_a_copy_with_one_panel_menu_gets_no_button_but_remembers_the_chat(self):
        theirs = self.app / "mods" / "sheet-tabs-mine"
        shutil.copytree(self.stock, theirs)
        source = (theirs / "main.js").read_text().replace(
            S.SHEET_ANCHOR, '.when(panelIcons, el => el.child(h_flex().id("panel-menu").child("Panels")))')
        (theirs / "main.js").write_text(source)
        self.set_title_bar("sheet-tabs-mine")
        self.assertEqual(self.run_script(), "")
        main = (theirs / "main.js").read_text()
        self.assertNotIn(S.MARK, main)
        self.assertEqual(S.PANEL_WIDTHS.search(main).group(0), S.PANEL_WIDTHS.search(source).group(0))
        self.assertIn(f'[...({S.ENABLED_BASE}), "bots-chat"];', main)
        self.assertEqual(S.find(self.doc(), "bots-chat")["content"], {"mod": "bots", "props": {"chat": True}})
        before = self.files()
        self.run_script()
        self.assertEqual(self.files(), before)

    def test_without_herdrs_title_bar_it_says_why_and_still_adds_the_blocks(self):
        shutil.rmtree(self.stock)
        said = self.run_script()
        self.assertIn("Herdr's sheet-tabs mod is not in", said)
        doc = self.doc()
        self.assertEqual(S.mod_of(S.find(doc, "tabs")), "sheet-tabs")
        self.assertIsNotNone(S.find(doc, "bots"))

    def test_a_title_bar_of_another_shape_is_left_alone(self):
        (self.stock / "main.js").write_text("export default class Tabs {}\n")
        said = self.run_script()
        self.assertIn("changed shape", said)
        self.assertFalse((self.app / "mods" / "sheet-tabs-bots").exists())
        self.assertEqual(S.mod_of(S.find(self.doc(), "tabs")), "sheet-tabs")

    def test_the_classic_title_bar_still_gets_its_copy(self):
        classic = self.app / "mods" / "tabs"
        classic.mkdir()
        (classic / "main.js").write_text(CLASSIC_MAIN)
        self.set_title_bar("tabs")
        self.run_script()
        main = (self.app / "mods" / "tabs-bots" / "main.js").read_text()
        self.assertIn(f"{S.CLASSIC_ANCHOR}\n      {S.CLASSIC_BUTTON}", main)
        self.assertIn(f'[...({S.ENABLED_BASE}), "bots-chat"];', main)
        self.assertEqual(S.mod_of(S.find(self.doc(), "tabs")), "tabs-bots")

    def test_a_docked_stray_copy_goes(self):
        self.run_script()
        doc = self.doc()
        doc["children"].append({"id": "stray", "type": "block", "size": {"px": 320},
                                "content": {"mod": "sheet-tabs-bots"}})
        self.write_layout(doc)
        self.assertIn("removed a stray sheet-tabs-bots block", subprocess.run(
            [sys.executable, str(SCRIPT), str(self.app)], capture_output=True, text=True).stdout)
        self.assertIsNone(S.find(self.doc(), "stray"))


if __name__ == "__main__":
    unittest.main()
