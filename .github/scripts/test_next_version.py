import hashlib
import io
import json
import tarfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError

from next_version import index_path, latest_version, next_version, published_release


class ReleaseVersionTests(unittest.TestCase):
    def test_initial_patch_and_minor_releases(self):
        for change in ("fix", "perf", "revert"):
            with self.subTest(change=change):
                self.assertEqual(next_version((0, 1, 0), [f"{change}(oci): bind values"]), (0, 1, 1))
        self.assertEqual(next_version((0, 1, 0), ["feat: add pooling"]), (0, 2, 0))

    def test_sparse_index_paths(self):
        for name, path in [("a", "1/a"), ("ab", "2/ab"), ("Syn", "3/s/syn"), ("serde", "se/rd/serde")]:
            with self.subTest(name=name):
                self.assertEqual(index_path(name), path)

    def test_feature_beats_patch_and_maintenance_changes_skip_release(self):
        self.assertEqual(next_version((0, 3, 1), ["fix: parse input", "feat: add report"]), (0, 4, 0))
        self.assertIsNone(next_version((0, 3, 1), ["docs: update usage", "ci: check formatting"]))

    def test_breaking_release_uses_the_latest_zero_x_crate(self):
        versions = ["0.1.0", "1.0.0", "0.2.0-rc.1"]
        base = latest_version(versions, manifest_major=0)
        self.assertEqual(base, (0, 1, 0))
        self.assertEqual(next_version(base, ["feat!: add model tables"]), (0, 2, 0))

    def test_breaking_footer_on_zero_x_takes_precedence_over_fixes(self):
        messages = ["fix: handle missing rows", "refactor: rename API\n\nBREAKING CHANGE: rename"]
        self.assertEqual(next_version((0, 2, 4), messages), (0, 3, 0))

    def test_followup_fix_stays_on_the_corrected_release_line(self):
        base = latest_version(["0.1.0", "0.2.0", "1.0.0"], manifest_major=0)
        self.assertEqual(next_version(base, ["fix: handle empty rows"]), (0, 2, 1))

    def test_stable_major_bumps_after_an_explicit_transition(self):
        self.assertEqual(next_version((1, 2, 3), ["refactor!: change API"]), (2, 0, 0))


class PublishedReleaseTests(unittest.TestCase):
    @patch("next_version.fetch")
    def test_first_publish_is_separate_from_trusted_publishing(self, fetch):
        fetch.side_effect = HTTPError("url", 404, "Not Found", {}, None)
        with self.assertRaisesRegex(SystemExit, "Publish the first version"):
            published_release("laravel-oracle-rust", 0)
        fetch.assert_called_once_with("https://index.crates.io/la/ra/laravel-oracle-rust")

    @patch("next_version.fetch")
    def test_registry_failures_are_not_treated_as_initial_releases(self, fetch):
        fetch.side_effect = HTTPError("url", 503, "Unavailable", {}, None)
        with self.assertRaises(HTTPError):
            published_release("laravel-oracle-rust", 0)

    @patch("next_version.fetch")
    def test_yanked_release_still_occupies_its_version(self, fetch):
        sha = "a" * 40
        metadata = json.dumps({"git": {"sha1": sha}}).encode()
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode="w:gz") as crate:
            info = tarfile.TarInfo("example-0.1.1/.cargo_vcs_info.json")
            info.size = len(metadata)
            crate.addfile(info, io.BytesIO(metadata))
        archive = data.getvalue()
        checksum = hashlib.sha256(archive).hexdigest()
        index = b'{"vers":"0.1.0","cksum":"old"}\n' + json.dumps(
            {"vers": "0.1.1", "cksum": checksum, "yanked": True}
        ).encode()
        fetch.side_effect = [index, archive]
        self.assertEqual(published_release("example", 0), ((0, 1, 1), sha))
        fetch.assert_called_with("https://static.crates.io/crates/example/example-0.1.1.crate")

    @patch("next_version.fetch")
    def test_rejects_corrupt_archive_before_reading_the_commit(self, fetch):
        fetch.side_effect = [b'{"vers":"0.1.0","cksum":"bad"}', b"wrong archive"]
        with self.assertRaisesRegex(SystemExit, "checksum mismatch"):
            published_release("example", 0)
