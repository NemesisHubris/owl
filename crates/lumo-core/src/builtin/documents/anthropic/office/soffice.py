"""
Helper for running LibreOffice (soffice) headless: a private throwaway profile, no display
needed, outside links cut from a copy of any document that is drawn, a time limit, and the whole
LibreOffice process group killed when the limit passes.

Usage:
    from office.soffice import run_soffice

    result = run_soffice(["--headless", "--convert-to", "pdf", "input.docx"])

Call soffice through run_soffice, not through subprocess with get_soffice_env():
the env dict names no user profile, and a non-root sandbox cannot bootstrap the default one --
soffice aborts with "User installation could not be completed" and converts nothing.
get_soffice_env() stays public for the callers that build their own argv (they must pass
-env:UserInstallation too).

Taken from anthropics/skills (skills/docx/scripts/office/soffice.py, commit c82f95b), which is
licensed under the Apache License 2.0 (see ../../LICENSE.txt in the Owl source).
Changes made for Owl, 2026-12-10:
  - Removed the LD_PRELOAD socket shim (it compiled C code into a fixed path in the shared temp
    folder and reused any file already there, so another local user could plant one). On a
    machine that blocks AF_UNIX sockets this now stops with a clear message instead.
  - run_soffice now has a default time limit (180 s) and starts LibreOffice in its own process
    group, which is killed on timeout, so no soffice.bin is left running.
"""

from __future__ import annotations

import contextlib
import os
import re
import shutil
import signal
import socket
import subprocess
import tempfile
import zipfile
from collections.abc import Iterable
from pathlib import Path


DEFAULT_TIMEOUT = 180


def get_soffice_env() -> dict:
    if _blocks_unix_sockets():
        raise RuntimeError(
            "This machine blocks the local sockets LibreOffice needs, so it cannot run here."
        )
    env = os.environ.copy()
    env["SAL_USE_VCLPLUGIN"] = "svp"
    return env


def _kill_group(proc: subprocess.Popen) -> None:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (AttributeError, ProcessLookupError, PermissionError):
        proc.kill()


def _run_in_group(cmd, env, timeout=None, capture_output=False, check=False, input=None, **popen):
    if capture_output:
        popen["stdout"] = subprocess.PIPE
        popen["stderr"] = subprocess.PIPE
    with subprocess.Popen(cmd, env=env, start_new_session=True, **popen) as proc:
        try:
            out, err = proc.communicate(input, timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            _kill_group(proc)
            proc.communicate()
            raise subprocess.TimeoutExpired(cmd, timeout, exc.output, exc.stderr) from None
        except BaseException:
            _kill_group(proc)
            raise
    result = subprocess.CompletedProcess(cmd, proc.returncode, out, err)
    if check and result.returncode:
        raise subprocess.CalledProcessError(result.returncode, cmd, out, err)
    return result


def run_soffice(args: Iterable[str], **kwargs) -> subprocess.CompletedProcess:
    args = list(args)
    kwargs.setdefault("timeout", DEFAULT_TIMEOUT)
    with contextlib.ExitStack() as stack:
        if not any(str(a).startswith("-env:UserInstallation") for a in args):
            profile = stack.enter_context(
                tempfile.TemporaryDirectory(prefix="lo_profile_", ignore_cleanup_errors=True)
            )
            args = [f"-env:UserInstallation={Path(profile).as_uri()}"] + args
        if _draws_the_document(args):
            copies = Path(stack.enter_context(
                tempfile.TemporaryDirectory(prefix="lo_input_", ignore_cleanup_errors=True)
            ))
            args = [_without_outside_links(str(a), copies / str(i)) for i, a in enumerate(args)]
        return _run_in_group(["soffice"] + args, get_soffice_env(), **kwargs)


_DRAWN_FORMATS = frozenset(
    {"pdf", "png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp", "svg", "eps", "emf", "wmf"}
)
_WEB_OR_MAIL = re.compile(r"^(?:https?|mailto):", re.I)
_RELS_NS = "http://schemas.openxmlformats.org/package/2006/relationships"
_NO_RELS = f'<Relationships xmlns="{_RELS_NS}"/>'.encode()
_MAX_RELS_BYTES = 32 * 1024 * 1024


def _draws_the_document(args: list) -> bool:
    for flag, value in zip(args, args[1:]):
        if str(flag) in ("--convert-to", "-convert-to"):
            return str(value).split(":")[0].lower() in _DRAWN_FORMATS
    return False


def _cut_outside_links(rels: bytes) -> bytes | None:
    from defusedxml import ElementTree

    try:
        root = ElementTree.fromstring(rels)
    except (ElementTree.ParseError, ValueError, LookupError):
        return _NO_RELS
    cut = False
    for entry in root.iter():
        if entry.get("TargetMode", "Internal") == "Internal":
            continue
        if _WEB_OR_MAIL.match(entry.get("Target", "")):
            continue
        entry.set("TargetMode", "External")
        entry.set("Target", "about:blank")
        cut = True
    if not cut:
        return None
    for element in root.iter():
        element.tag = element.tag.rsplit("}", 1)[-1]
    root.set("xmlns", _RELS_NS)
    return ElementTree.tostring(root)


def _without_outside_links(arg: str, folder: Path) -> str:

    if not os.path.isfile(arg) or not zipfile.is_zipfile(arg):
        return arg
    with open(arg, "rb") as file:
        if file.read(4) != b"PK\x03\x04":  
            return arg
    with zipfile.ZipFile(arg) as package:
        cut = {}
        for member in package.infolist():
            if member.filename.lower().endswith(".rels"):
                try:
                    data = package.read(member) if member.file_size <= _MAX_RELS_BYTES else None
                except Exception:  
                    data = None
                rels = _NO_RELS if data is None else _cut_outside_links(data)
                if rels is not None:
                    cut[member.filename] = rels
        if not cut:
            return arg
        folder.mkdir()
        copy = folder / Path(arg).name
        with zipfile.ZipFile(copy, "w") as out:
            for member in package.infolist():
                entry = zipfile.ZipInfo(member.filename, member.date_time)
                entry.compress_type = member.compress_type
                if member.filename in cut:
                    entry.compress_type = zipfile.ZIP_DEFLATED  
                    out.writestr(entry, cut[member.filename])
                else:
                    with package.open(member) as source, out.open(entry, "w", force_zip64=True) as target:
                        shutil.copyfileobj(source, target)
    return str(copy)


def _blocks_unix_sockets() -> bool:
    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.close()
        return False
    except (OSError, AttributeError):
        return True


if __name__ == "__main__":
    import sys
    result = run_soffice(sys.argv[1:])
    sys.exit(result.returncode)
