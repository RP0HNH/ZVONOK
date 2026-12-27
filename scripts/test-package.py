"""Exercise the local installer without UI, elevation, registry or desktop writes."""
import hashlib
import io
import os
from pathlib import Path
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "dist"
BUILD = ROOT / "target/x86_64-pc-windows-msvc/release/zvonok.exe"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def verify():
    lines = (DIST / "SHA256SUMS.txt").read_text().splitlines()
    assert sorted(line.split("  ")[1] for line in lines) == sorted([
        "ZVONOK-Setup.zip", "ZVONOK-portable.zip", "RELEASE_NOTES.md"
    ])
    for line in lines:
        expected, name = line.split("  ")
        assert digest((DIST / name).read_bytes()) == expected, name
    with zipfile.ZipFile(DIST / "ZVONOK-Setup.zip") as setup:
        assert sorted(setup.namelist()) == sorted([
            "CheckNetwork.bat", "Install.bat", "Uninstall.bat", "README.txt", "RELEASE_NOTES.md",
            "WINTUN-LICENSE.txt", "wintun.dll", "ZVONOK-portable.zip"
        ])
        assert setup.testzip() is None
        for item in setup.namelist():
            assert setup.read(item) == (DIST / item).read_bytes()
        with zipfile.ZipFile(io.BytesIO(setup.read("ZVONOK-portable.zip"))) as portable:
            assert sorted(portable.namelist()) == sorted(
                "ZVONOK-portable/" + f for f in
                ["LICENSE.txt", "README.txt", "THIRD_PARTY_LICENSES.txt", "ZVONOK.exe"])
            assert portable.testzip() is None
            assert portable.read("ZVONOK-portable/ZVONOK.exe") == BUILD.read_bytes()
    print("CRC, contents, SHA-256 and release binary OK")


def run_test(work):
    env = dict(os.environ, LOCALAPPDATA=str(work / "Локальные данные"),
               APPDATA=str(work / "Профили"))
    profile = Path(env["APPDATA"]) / "ZVONOK"
    profile.mkdir(parents=True)
    canary = profile / "sentinel.txt"
    canary.write_bytes(b"preserve")
    dest = Path(env["LOCALAPPDATA"]) / "Programs/ZVONOK"
    exe = dest / "ZVONOK.exe"
    with zipfile.ZipFile(DIST / "ZVONOK-Setup.zip") as setup:
        setup.extractall(work)

    def invoke(action="Install", expected=True):
        result = subprocess.run([env["COMSPEC"], "/d", "/c", action+".bat", "/quiet"],
                                cwd=work, env=env, capture_output=True, timeout=40)
        output = (result.stdout + result.stderr).decode("utf-8", "replace")
        assert (result.returncode == 0) == expected, output
        assert str(dest) in output, output
        assert canary.read_bytes() == b"preserve"
        return output

    invoke()
    assert exe.read_bytes() == BUILD.read_bytes()
    assert not (dest / "wintun.dll").exists()
    invoke()
    exe.write_bytes(b"previous")
    invoke()
    assert exe.read_bytes() == BUILD.read_bytes()
    print("Install, reinstall and replacement OK")
    exe.write_bytes(b"previous")
    license_file = dest / "THIRD_PARTY_LICENSES.txt"
    license_file.unlink()
    license_file.mkdir()
    invoke(expected=False)
    assert exe.read_bytes() == b"previous"
    assert len(list(dest.iterdir())) == 5
    license_file.rmdir()
    invoke()
    assert exe.read_bytes() == BUILD.read_bytes()
    with (work / "ZVONOK-portable.zip").open("ab") as damaged:
        damaged.write(b"damage")
    assert "контрольная сумма" in invoke(expected=False)
    print("Rollback and corruption rejection OK")
    invoke("Uninstall")
    assert not dest.exists()
    print("Uninstall and profile preservation OK")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Requires assertions")
    verify()
    with tempfile.TemporaryDirectory(prefix="тест сборки ", dir=ROOT / "target") as tmp:
        run_test(Path(tmp))
