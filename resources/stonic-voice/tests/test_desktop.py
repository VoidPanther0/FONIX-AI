"""desktop.py ke bina-nuksan wale hisse: naam ka mel, apna pehra, tools ka naqsha.

Chalte hue app ko kholna / band karna yahan nahi (wo user ke PC par chalta hai);
sirf woh cheezein jo parh kar jaanchi ja sakti hain.

Chalane ka tareeqa (voice-runtime venv se):
    python -m unittest discover -s tests -p "test_desktop.py"
"""

from __future__ import annotations

import os
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from stonic_voice import desktop  # noqa: E402


class Names(unittest.TestCase):
    def test_fold_aur_words(self):
        self.assertEqual(desktop.fold("Visual Studio Code!"), "visualstudiocode")
        self.assertEqual(desktop.words("Visual Studio Code"), ["visual", "studio", "code"])

    def test_score_tarteeb(self):
        exact = desktop.score("whatsapp", "WhatsApp")
        part = desktop.score("chrome", "Google Chrome")
        words = desktop.score("vs code", "Visual Studio Code")
        self.assertEqual(exact, 100)
        self.assertGreater(part, 0)
        self.assertLess(part, exact)
        self.assertGreater(words, 0)
        self.assertLess(words, part)

    def test_score_kuch_nahi(self):
        for query, name in (("", "Chrome"), ("chrome", ""), ("zzz", "Chrome"), ("sp", "Chrome")):
            self.assertEqual(desktop.score(query, name), 0, (query, name))

    def test_short_naam_poore_hi_maane(self):
        wps = {"process": "wps.exe", "title": "WPS Office"}
        whatsapp = {"process": "WhatsApp.exe", "title": "WhatsApp"}
        # Do huroof har cheez ka shuru hote hain: "wp" sirf poore process se.
        self.assertFalse(desktop._matches(wps, "wp"))
        self.assertFalse(desktop._matches(whatsapp, "wp"))
        self.assertTrue(desktop._matches(whatsapp, "whatsapp"))
        self.assertTrue(desktop._matches(whatsapp, "what"))

    def test_window_title_bhi_naam_hai(self):
        row = {"process": "WINWORD.EXE", "title": "Minutes - Word"}
        self.assertTrue(desktop._matches(row, "word"))

    def test_best_match_shorter_jeetta_hai(self):
        candidates = [("Chrome Remote Desktop", "a.lnk"), ("Google Chrome", "b.lnk")]
        self.assertEqual(desktop._best_match("chrome", candidates)[1], "b.lnk")
        self.assertEqual(desktop._best_match("remote", candidates)[1], "a.lnk")

    def test_best_match_kuch_nahi(self):
        self.assertIsNone(desktop._best_match("zzz", [("Chrome", "a.lnk")]))


@unittest.skipUnless(os.name == "nt", "Windows ki windows")
class OwnGuard(unittest.TestCase):
    def test_apna_process_darakht_mehfooz(self):
        own = desktop.own_pids()
        self.assertIn(os.getpid(), own)

    def test_windows_parhna(self):
        rows = desktop._windows()
        self.assertIsInstance(rows, list)
        for row in rows:
            self.assertIn("hwnd", row)
            self.assertIn("pid", row)
            self.assertTrue(row["title"])

    def test_saamne_wali_kabhi_apni_nahi(self):
        row = desktop._rows_of("")
        own = desktop.own_pids()
        for item in row:
            self.assertNotIn(item["pid"], own)

    def test_start_menu_feharist(self):
        apps = desktop._start_menu_shortcuts()
        self.assertGreater(len(apps), 0)
        names = [name for name, _path in apps]
        self.assertEqual(len(names), len(set(desktop.fold(n) for n in names)))

    def test_shortcut_ka_target(self):
        apps = desktop._start_menu_shortcuts()
        target = desktop._resolve_shortcut(apps[0][1])
        # Kuch shortcuts (UWP / shell) ka exe nahi hota - magar kabhi girta nahi.
        self.assertIsInstance(target, str)

    def test_clipboard_likhna_parhna(self):
        original = desktop._clipboard_get()
        probe = "fonix clipboard test 123"
        try:
            self.assertEqual(desktop._clipboard_set(probe), probe)
            self.assertEqual(desktop._clipboard_get(), probe)
        finally:
            desktop._clipboard_set(original)


class Specs(unittest.TestCase):
    def test_naam_ek_ek_aur_valid(self):
        specs = desktop.tool_specs()
        names = [name for name, _d, _s in specs]
        self.assertEqual(len(names), len(set(names)))
        for name, description, schema in specs:
            self.assertTrue(name)
            self.assertTrue(description)
            self.assertEqual(schema["type"], "object")
            self.assertIsInstance(schema["properties"], dict)

    def test_sdk_tools_bante_hain(self):
        tools = desktop.DesktopTools().sdk_tools()
        self.assertEqual(len(tools), len(desktop.tool_specs()))


if __name__ == "__main__":
    unittest.main()
