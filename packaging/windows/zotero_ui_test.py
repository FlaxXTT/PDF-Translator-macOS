"""Exercise the real Zotero app and plugin with a blank, isolated Windows profile."""

import argparse
import json
import os
from pathlib import Path
from subprocess import Popen, run
import tempfile
from time import sleep
import winreg

from pywinauto import Desktop, keyboard

from smoke import api, eventually


def visible_control(pid, title, control_type):
    for window in Desktop(backend="uia").windows(process=pid):
        for wrapper in window.descendants(title=title, control_type=control_type):
            if wrapper.is_visible():
                return wrapper
    return None


def read_bridge(data):
    return json.loads((data / "bridge.json").read_bytes())


def test(zotero, app):
    assert os.environ.get("GITHUB_ACTIONS") == "true", "Use a disposable GitHub Windows runner"
    data = Path(os.environ["LOCALAPPDATA"]) / "Hermeneuein"
    assert not data.exists(), "This test requires a clean Windows user"
    data.mkdir()
    with tempfile.TemporaryDirectory(prefix="zotero-parity-", ignore_cleanup_errors=True) as tmp:
        root = Path(tmp).resolve()
        roaming = root / "Roaming"
        profiles_root = roaming / "Zotero" / "Zotero"
        profile = profiles_root / "Profiles" / "parity"
        profile.mkdir(parents=True)
        preferences = {
            "extensions.zotero.firstRun2": False,
            "extensions.zotero.firstRunGuidance": False,
            "extensions.zotero.dataDir": str(root / "library"),
            "extensions.zotero.useDataDir": True,
            "extensions.zotero.reportTranslationFailure": False,
            "app.update.enabled": False,
            "extensions.update.enabled": False,
            "intl.locale.requested": "en-US",
        }
        (root / "library").mkdir()
        (profile / "prefs.js").write_text(
            "".join(f"user_pref({json.dumps(key)}, {json.dumps(value)});\n" for key, value in preferences.items()),
            encoding="utf-8",
        )
        (profiles_root / "profiles.ini").write_text(
            "[Profile0]\nName=Fixture\nIsRelative=1\nPath=Profiles/parity\nDefault=1\n",
            encoding="ascii",
        )
        registry = r"Software\Microsoft\Windows\CurrentVersion\App Paths\zotero.exe"
        with winreg.CreateKey(winreg.HKEY_CURRENT_USER, registry) as key:
            winreg.SetValueEx(key, "", 0, winreg.REG_SZ, str(zotero))

        env = {**os.environ, "APPDATA": str(roaming), "HERMENEUEIN_DATA": str(data), "HERMENEUEIN_NO_OPEN": "1"}
        zotero_process = Popen([str(zotero), "-profile", str(profile)], env=env)
        translator = Popen([str(app), "--browser"], env=env)
        try:
            base = eventually(lambda: read_bridge(data).get("url"))
            eventually(lambda: api(base, "/api/zotero/plugin-status")["zotero_running"])
            eventually(lambda: (root / "library" / "zotero.sqlite").is_file(), seconds=35)
            installed = api(base, "/api/zotero/plugin-install", {}, timeout=50)["status"]
            assert installed["plugin_installed"], "The plugin was not copied to the fixture profile"
            status = eventually(lambda: api(base, "/api/zotero/plugin-status"),
                                lambda value: value["plugin_enabled"], 24)
            assert status["profile_count"] == 1
            marker = json.loads((data / "zotero-plugin.json").read_bytes())
            pid = marker["pid"]
            assert (profile / "extensions" / "pdf-translator@hermeneuein.app.xpi").is_file()
            print("The bundled XPI started in Zotero under the expected Windows profile.")
            translator.terminate()
            translator.wait(10)
            (data / "bridge.json").unlink(missing_ok=True)

            def open_from_tools():
                tools = visible_control(pid, "Tools", "MenuItem")
                if tools:
                    tools.click_input()
                else:
                    main = eventually(lambda: next(iter(Desktop(backend="uia").windows(process=pid, title_re=".*Zotero.*")), None), seconds=12)
                    main.set_focus()
                    keyboard.send_keys("%t")
                command = eventually(lambda: visible_control(pid, "打开 PDF Translator", "MenuItem"), seconds=12)
                command.click_input()

            open_from_tools()
            bridge = eventually(lambda: read_bridge(data), seconds=25)
            assert api(bridge["url"], "/api/state")
            open_from_tools()
            sleep(1.5)
            assert read_bridge(data)["pid"] == bridge["pid"]
            print("The real Zotero Tools menu launches the app and reuses its running Windows instance.")
        finally:
            for process in (translator, zotero_process):
                if process.poll() is None:
                    process.terminate()
                    process.wait(10)
            # The restarted Zotero and the menu-launched app belong to this disposable job.
            for image in ("zotero.exe", "PDF Translator.exe"):
                run(["taskkill", "/F", "/T", "/IM", image], capture_output=True)
            winreg.DeleteKey(winreg.HKEY_CURRENT_USER, registry)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("zotero", type=Path)
    parser.add_argument("app", type=Path)
    args = parser.parse_args()
    test(args.zotero.resolve(), args.app.resolve())
