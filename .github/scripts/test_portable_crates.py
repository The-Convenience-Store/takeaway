import pathlib
import tempfile
import unittest

import portable_crates as p


class PortableCrates(unittest.TestCase):
    def test_the_real_list_is_clean(self):
        self.assertEqual(p.problems(), [])

    def make(self, tmp, crate_src, listed):
        root = pathlib.Path(tmp)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
        d = root / "crates" / "a"
        (d / "src").mkdir(parents=True)
        (d / "Cargo.toml").write_text('[package]\nname = "a"\n')
        (d / "src" / "lib.rs").write_text(crate_src)
        lst = root / "list.txt"
        lst.write_text(listed)
        return root, lst

    def test_a_macos_cfg_is_refused(self):
        with tempfile.TemporaryDirectory() as t:
            root, lst = self.make(t, '#[cfg(target_os = "macos")]\nfn x() {}\n', "a\n")
            self.assertIn("Apple-only", " ".join(p.problems(root, lst)))

    def test_swift_is_refused(self):
        with tempfile.TemporaryDirectory() as t:
            root, lst = self.make(t, "use swift_rs::swift;\n", "a\n")
            self.assertTrue(p.problems(root, lst))

    def test_unknown_unsorted_and_clean(self):
        with tempfile.TemporaryDirectory() as t:
            root, lst = self.make(t, "pub fn x() {}\n", "a\n")
            self.assertEqual(p.problems(root, lst), [])
            lst.write_text("b\na\n")
            self.assertEqual(len(p.problems(root, lst)), 2)  # unsorted, and b does not exist

    def test_a_new_crate_defaults_to_the_mac(self):
        self.assertNotIn("brand-new-crate", p.listed())

    def test_no_gpl_code_reaches_the_phone(self):
        self.assertEqual(p.ios_problems(), [])
        # The Mac's recorder turns the call capture on; the guard must follow the feature to it.
        self.assertIn("transcript -> audio brings GPL", " ".join(p.ios_problems(start="transcription-core")))

    def test_the_mac_encoder_stays_off_the_phone(self):
        # The same crate with the Mac's format on: the guard must see LAME behind it.
        self.assertIn("mp3 links LAME", " ".join(p.ios_problems(start="listener-core")))

    def test_the_gpl_guard_reads_the_phone_app_itself(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            (root / "Cargo.toml").write_text('[workspace]\nmembers = ["ios-core"]\n')
            (root / "ios-core").mkdir()
            (root / "ios-core/Cargo.toml").write_text('[package]\nname = "ios-core"\n')
            (root / "apps/ios").mkdir(parents=True)
            (root / "apps/ios/Copied.swift").write_text("// SPDX-License-Identifier: GPL-3.0-or-later\n")
            self.assertIn("apps/ios holds GPL", " ".join(p.ios_problems(root)))

    def test_the_gpl_guard_follows_features(self):
        with tempfile.TemporaryDirectory() as t:
            root = pathlib.Path(t)
            (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
            manifests = {
                "ios-core": '[dependencies]\nmiddle = { path = "../middle" }\n',
                "middle": '[features]\ndefault = []\ncapture = ["dep:gpl"]\n[dependencies]\ngpl = { path = "../gpl", optional = true }\n',
                "gpl": 'license = "GPL-3.0-or-later"\n',
            }
            for name, body in manifests.items():
                (root / "crates" / name).mkdir(parents=True)
                (root / "crates" / name / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n{body}')
            self.assertEqual(p.ios_problems(root), [])
            middle = root / "crates" / "middle" / "Cargo.toml"
            middle.write_text(middle.read_text().replace("default = []", 'default = ["capture"]'))
            self.assertIn("middle -> gpl", " ".join(p.ios_problems(root)))


if __name__ == "__main__":
    unittest.main()
