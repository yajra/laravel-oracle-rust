import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import install


class InstallTest(unittest.TestCase):
    def test_reinstall_preserves_local_edits(self):
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "local crates"
            dest.mkdir()
            install.install(dest)
            install.install(dest)
            facade = dest / "laravel-rust/Cargo.toml"
            self.assertIn("database-oracle", facade.read_text())
            self.assertTrue((facade.parent / "resources/views/mail/layout.html").is_file())
            driver = dest / "laravel-rust-database/src/db/driver/oracle/mod.rs"
            self.assertEqual(driver.read_bytes(), (install.ROOT / "driver/mod.rs").read_bytes())
            driver.write_text("local edit")
            with self.assertRaisesRegex(ValueError, "differs"):
                install.install(dest)
            self.assertEqual(driver.read_text(), "local edit")

    def test_corrupt_cache_leaves_no_installation(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, CARGO_HOME=tmp):
            dest = Path(tmp) / "vendor"
            cached = Path(tmp) / "registry/cache/test/laravel-rust-0.3.0.crate"
            cached.parent.mkdir(parents=True)
            cached.write_bytes(b"bad archive")
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                install.install(dest)
            self.assertFalse(dest.exists())
