import importlib.util
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


SPEC = importlib.util.spec_from_file_location("gui_report", Path(__file__).with_name("gui_report.py"))
assert SPEC and SPEC.loader
report = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(report)


class ReportTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name).resolve() / "request"
        self.root.mkdir(mode=0o700)
        self.directory = os.open(self.root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        self.addCleanup(os.close, self.directory)
        self.stream = io.StringIO()
        self.custody = mock.Mock(return_value=None)

    def emit(self, error=None, **kwargs):
        return report.report_preclaim_failure(
            self.root, self.directory, error or AssertionError("private detail"),
            stage=kwargs.pop("stage", "inputs"), claim_owned=kwargs.pop("claim_owned", False),
            validate_custody=self.custody, stream=self.stream, **kwargs,
        )

    def diagnostic(self):
        return json.loads(self.stream.getvalue())

    def test_preclaim_error_produces_exclusive_private_failure_not_a_claim(self):
        self.assertEqual(self.emit(subprocess.TimeoutExpired(["private-command"], 20), stage="storage_temp"), 1)
        path = self.root / report.FAILURE_FILE
        record = json.loads(path.read_bytes())
        self.assertEqual(record, {"version": 1, "phase": "preclaim_failed", "stage": "storage_temp",
                                  "error_type": "TimeoutExpired", "claim_owned": False, "dispatched": False})
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        self.assertEqual(set(p.name for p in self.root.iterdir()), {report.FAILURE_FILE})
        self.assertEqual(self.diagnostic()["failure_receipt"], "published")
        self.assertEqual(self.custody.call_count, 2)
        self.assertNotIn("private", path.read_text() + self.stream.getvalue())

    def test_existing_failure_is_never_overwritten(self):
        path = self.root / report.FAILURE_FILE
        path.write_bytes(b"first failure")
        before = path.stat().st_ino
        self.assertEqual(self.emit(ValueError("second private failure")), 1)
        self.assertEqual(path.read_bytes(), b"first failure")
        self.assertEqual(path.stat().st_ino, before)
        self.assertEqual(self.diagnostic()["error_type"], "ValueError")
        self.assertEqual(self.diagnostic()["failure_receipt"], "unavailable")

    def test_symlink_destination_is_never_followed(self):
        target = self.root.parent / "keep"
        target.write_text("unchanged")
        (self.root / report.FAILURE_FILE).symlink_to(target)
        self.assertEqual(self.emit(), 1)
        self.assertEqual(target.read_text(), "unchanged")
        self.assertEqual(self.diagnostic()["failure_receipt"], "unavailable")

    def test_moved_or_replaced_namespace_refuses_publication(self):
        self.root.rename(self.root.with_name("retired"))
        self.root.mkdir(mode=0o700)
        self.assertEqual(self.emit(), 1)
        self.assertEqual(list(self.root.iterdir()), [])
        self.assertFalse((self.root.with_name("retired") / report.FAILURE_FILE).exists())
        self.assertEqual(self.diagnostic()["failure_receipt"], "unavailable")

    def test_unqualified_directory_and_custody_failure_refuse_before_write(self):
        self.root.chmod(0o750)
        self.assertEqual(self.emit(), 1)
        self.assertEqual(list(self.root.iterdir()), [])
        self.root.chmod(0o700)
        self.stream = io.StringIO()
        self.custody.side_effect = ValueError("ACL or ancestor changed")
        self.assertEqual(self.emit(), 1)
        self.assertEqual(list(self.root.iterdir()), [])

    def test_partial_publication_keeps_original_exception_and_partial_evidence(self):
        write = os.write
        calls = []
        def partial(fd, data):
            if calls:
                raise OSError("private write error")
            calls.append(True)
            return write(fd, data[:7])
        with mock.patch.object(report.os, "write", side_effect=partial):
            self.assertEqual(self.emit(PermissionError("original secret")), 1)
        self.assertEqual((self.root / report.FAILURE_FILE).stat().st_size, 7)
        self.assertEqual(self.diagnostic()["error_type"], "PermissionError")
        self.assertEqual(self.diagnostic()["failure_receipt"], "unavailable")
        self.assertNotIn("secret", self.stream.getvalue())

    def test_false_custody_result_is_not_confirmation(self):
        self.custody.return_value = False
        self.assertEqual(self.emit(), 1)
        self.assertEqual(list(self.root.iterdir()), [])
        self.assertEqual(self.diagnostic()["failure_receipt"], "unavailable")

    def test_post_write_custody_failure_is_unavailable_without_deleting_evidence(self):
        self.custody.side_effect = [None, ValueError("custody changed")]
        self.assertEqual(self.emit(), 1)
        self.assertTrue((self.root / report.FAILURE_FILE).is_file())
        self.assertEqual(self.diagnostic()["failure_receipt"], "unavailable")

    def test_custom_exception_names_and_unknown_stages_do_not_leak(self):
        private_type = type("PrivateAccountName", (Exception,), {})
        self.assertEqual(self.emit(private_type("private value"), stage="private-path"), 1)
        self.assertEqual(self.diagnostic()["error_type"], "Exception")
        self.assertEqual(self.diagnostic()["stage"], "unknown")
        self.assertNotIn("private", self.stream.getvalue().lower())

    def test_claimed_or_uncertain_actor_cannot_publish_preclaim_failure(self):
        for owned in (True, None, 0):
            with self.subTest(owned=owned), self.assertRaisesRegex(ValueError, "claim_already_owned"):
                self.emit(claim_owned=owned)
        self.assertEqual(list(self.root.iterdir()), [])
        self.assertEqual(self.stream.getvalue(), "")

    def test_broken_stderr_does_not_turn_failure_into_success(self):
        self.stream = mock.Mock()
        self.stream.write.side_effect = OSError("closed")
        self.assertEqual(self.emit(), 1)
        self.assertTrue((self.root / report.FAILURE_FILE).exists())

    def test_process_can_exit_nonzero_before_claim_without_printing_error_values(self):
        code = """
import importlib.util,os,pathlib,sys
s=importlib.util.spec_from_file_location('report',sys.argv[1]);m=importlib.util.module_from_spec(s);s.loader.exec_module(m)
root=pathlib.Path(sys.argv[2]);fd=os.open(root,os.O_RDONLY|os.O_DIRECTORY)
try:
    try: raise RuntimeError('private payload')
    except BaseException as error:
        status=m.report_preclaim_failure(root,fd,error,stage='inputs',claim_owned=False,validate_custody=lambda fd:None)
finally: os.close(fd)
raise SystemExit(status)
"""
        p = subprocess.run([sys.executable, "-B", "-c", code, str(Path(report.__file__).resolve()), str(self.root)],
                           capture_output=True, text=True, timeout=10)
        self.assertEqual(p.returncode, 1)
        self.assertEqual(p.stdout, "")
        self.assertEqual(json.loads(p.stderr)["error_type"], "RuntimeError")
        self.assertNotIn("private", p.stderr)
        self.assertFalse((self.root / "claimed.json").exists())


if __name__ == "__main__":
    unittest.main()
