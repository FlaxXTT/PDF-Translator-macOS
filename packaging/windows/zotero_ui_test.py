"""Exercise the real Zotero app and plugin with a blank, isolated Windows profile."""

import argparse
import json
import os
from pathlib import Path
from subprocess import Popen, run
import tempfile
from time import sleep
from urllib.error import HTTPError
import winreg

from pywinauto import Desktop, keyboard

from smoke import api, eventually


def zotero_window():
    return next((window for window in Desktop(backend="win32").windows(
        class_name="MozillaWindowClass", title_re=".*Zotero.*",
    ) if window.is_visible()), None)


def visible_control(pid, title, control_type):
    for window in Desktop(backend="uia").windows(process=pid):
        for wrapper in window.descendants(title=title, control_type=control_type):
            if wrapper.is_visible():
                return wrapper
    return None


def click_tools(pid, label):
    window = eventually(zotero_window, seconds=12)
    window.set_focus()
    tools = visible_control(pid, "Tools", "MenuItem")
    if tools:
        tools.click_input()
    else:
        keyboard.send_keys("%t")
    entry = eventually(lambda: visible_control(pid, label, "MenuItem"), seconds=12)
    entry.click_input()


def read_bridge(data):
    return json.loads((data / "bridge.json").read_bytes())


def test(zotero, app, output):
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
            eventually(zotero_window, seconds=35)
            try:
                installed = api(base, "/api/zotero/plugin-install", {}, timeout=50)["status"]
            except HTTPError as error:
                raise AssertionError(error.read().decode("utf-8")) from error
            assert installed["plugin_installed"], "The plugin was not copied to the fixture profile"
            registered = eventually(lambda: api(base, "/api/zotero/plugin-status"),
                                    lambda value: value["plugin_recognized"], 24)
            if not registered["plugin_enabled"] and not registered["plugin_configured"]:
                print("Zotero recognized the bundled XPI and requires enablement.")
                main = eventually(zotero_window, seconds=12)
                click_tools(main.process_id(), "Plugins")

                def enable_button():
                    for window in Desktop(backend="uia").windows(process=main.process_id()):
                        for wrapper in window.descendants():
                            label = wrapper.window_text().casefold()
                            if wrapper.is_visible() and (label == "enable" or label.startswith("enable ")):
                                return wrapper
                    return None

                try:
                    eventually(enable_button, seconds=15).click_input()
                except AssertionError:
                    for index, window in enumerate(Desktop(backend="uia").windows(process=main.process_id())):
                        if window.is_visible():
                            window.capture_as_image().save(output / f"zotero-window-{index}.png")
                            for wrapper in window.descendants():
                                label = wrapper.window_text()
                                if label.strip() and wrapper.is_visible():
                                    print(wrapper.element_info.control_type, label)
                    raise
                print("Zotero recognized the bundled XPI and required a user click to enable it.")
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

            click_tools(pid, "打开 PDF Translator")
            bridge = eventually(lambda: read_bridge(data), seconds=25)
            assert api(bridge["url"], "/api/state")
            click_tools(pid, "打开 PDF Translator")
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
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    test(args.zotero.resolve(), args.app.resolve(), args.output.resolve())
