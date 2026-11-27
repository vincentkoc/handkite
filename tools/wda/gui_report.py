"""Publish redacted pre-claim signer failures without granting admission."""

import json
import os
from pathlib import Path
import stat
import subprocess
import sys
from typing import Callable, TextIO


FAILURE_FILE = "preclaim-failure.json"
STAGES = frozenset((
    "namespace", "inputs", "storage_volume", "storage_temp", "capacity",
    "load", "console", "unknown",
))
ERROR_TYPES = (
    AssertionError, OSError, FileNotFoundError, PermissionError, TimeoutError,
    ValueError, TypeError, RuntimeError, subprocess.TimeoutExpired,
    subprocess.CalledProcessError, KeyboardInterrupt, SystemExit,
)


def _bound_root(root: Path, directory: int, validate_custody: Callable[[int], None]):
    """The caller retains its existing ancestor and ACL custody checks."""
    if not root.is_absolute():
        raise ValueError("root_unqualified")
    held = os.fstat(directory)
    current = os.stat(root, follow_symlinks=False)
    if (not stat.S_ISDIR(held.st_mode) or held.st_uid != os.geteuid()
            or stat.S_IMODE(held.st_mode) != 0o700 or held.st_nlink < 1
            or (held.st_dev, held.st_ino) != (current.st_dev, current.st_ino)
            or not stat.S_ISDIR(current.st_mode)):
        raise ValueError("root_unqualified")
    if validate_custody(directory) is not None:
        raise ValueError("custody_not_confirmed")
    return held.st_dev, held.st_ino


def _publish(root: Path, directory: int, payload: bytes,
             validate_custody: Callable[[int], None]) -> None:
    identity = _bound_root(root, directory, validate_custody)
    fd = os.open(FAILURE_FILE, os.O_WRONLY | os.O_CREAT | os.O_EXCL |
                 os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=directory)
    try:
        held = os.fstat(fd)
        if (not stat.S_ISREG(held.st_mode) or held.st_uid != os.geteuid()
                or stat.S_IMODE(held.st_mode) != 0o600 or held.st_nlink != 1):
            raise ValueError("receipt_unqualified")
        remaining = memoryview(payload)
        while remaining:
            count = os.write(fd, remaining)
            if count <= 0:
                raise OSError("receipt_write_failed")
            remaining = remaining[count:]
        os.fsync(fd)
        current = os.stat(FAILURE_FILE, dir_fd=directory, follow_symlinks=False)
        if ((current.st_dev, current.st_ino) != (held.st_dev, held.st_ino)
                or not stat.S_ISREG(current.st_mode) or current.st_uid != held.st_uid
                or stat.S_IMODE(current.st_mode) != 0o600
                or current.st_nlink != 1 or current.st_size != len(payload)):
            raise ValueError("receipt_changed")
        if _bound_root(root, directory, validate_custody) != identity:
            raise ValueError("root_changed")
        os.fsync(directory)
    finally:
        os.close(fd)


def report_preclaim_failure(root: Path, directory: int, error: BaseException, *,
                            stage: str, claim_owned: bool,
                            validate_custody: Callable[[int], None],
                            stream: TextIO = None) -> int:
    """Return exit status 1, retaining the original failure if publication fails.

    Use only before this actor owns its claim. The caller must qualify and hold
    the namespace descriptor, supply its unchanged custody checks, and exit
    with the returned status. No receipt proves that another actor did nothing;
    consumers must still reconcile claim/child/result state and never replay.
    """
    if claim_owned is not False:
        raise ValueError("claim_already_owned_or_uncertain")
    error_name = next((t.__name__ for t in ERROR_TYPES if type(error) is t), "Exception")
    record = {
        "version": 1, "phase": "preclaim_failed",
        "stage": stage if type(stage) is str and stage in STAGES else "unknown",
        "error_type": error_name, "claim_owned": False, "dispatched": False,
    }
    payload = (json.dumps(record, sort_keys=True) + "\n").encode("utf-8")
    try:
        _publish(root, directory, payload, validate_custody)
        record["failure_receipt"] = "published"
    except BaseException:
        # Keep partial evidence and the original failure. No publication retry.
        record["failure_receipt"] = "unavailable"
    try:
        target = stream if stream is not None else sys.stderr
        target.write(json.dumps(record, sort_keys=True) + "\n")
        target.flush()
    except BaseException:
        pass  # A nonzero process exit remains observable if stderr also fails.
    return 1
