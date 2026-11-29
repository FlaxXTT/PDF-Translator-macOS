"""Synthetic reader and workbench checks using the published or installed app."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.parse import quote
from urllib.request import ProxyHandler, build_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright

from smoke import api, eventually, write_pdf


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


@contextmanager
def running(app, env, native):
    args = [str(app)] if native else [str(app), "--browser"]
    data = Path(env["HERMENEUEIN_DATA"])
    (data / "bridge.json").unlink(missing_ok=True)

    def endpoint():
        bridge = json.loads((data / "bridge.json").read_bytes())
        if api(bridge["url"], "/api/state"):
            return bridge

    # Hosted Windows runs steps elevated. Start the native UI with a normal
    # desktop token so the runner exercises the same WebView2 as a normal user.
    if native and os.environ.get("GITHUB_ACTIONS") == "true":
        task = f"PDFTranslatorUITest-{uuid4().hex}"
        launcher = data.parent / "launch.cmd"
        def cmd_escape(value):
            return value.replace("%", "%%")
        variables = ("HERMENEUEIN_DATA", "HERMENEUEIN_NO_OPEN", "WEBVIEW2_USER_DATA_FOLDER",
                     "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", "NO_PROXY")
        launcher.write_text(
            "@echo off\n" + "".join(f'set "{name}={cmd_escape(env[name])}"\n' for name in variables)
            + f'"{cmd_escape(str(app))}"\n', encoding="ascii",
        )
        subprocess.run(
            ["schtasks", "/create", "/tn", task, "/tr", f'cmd.exe /d /c ""{launcher}""',
             "/sc", "once", "/st", "00:00", "/ru", os.environ["USERNAME"], "/it", "/rl", "limited", "/f"],
            check=True, capture_output=True,
        )
        try:
            subprocess.run(["schtasks", "/run", "/tn", task], check=True, capture_output=True)
            bridge = eventually(endpoint)
            yield bridge["pid"], bridge["url"]
        finally:
            if 'bridge' in locals():
                subprocess.run(["taskkill", "/F", "/PID", str(bridge["pid"]), "/T"], capture_output=True)
            subprocess.run(["schtasks", "/end", "/tn", task], capture_output=True)
            subprocess.run(["schtasks", "/delete", "/tn", task, "/f"], capture_output=True)
    else:
        process = subprocess.Popen(args, env=env)
        try:
            bridge = eventually(endpoint)
            assert process.pid == bridge["pid"]
            yield process.pid, bridge["url"]
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(10)


def seed(base, pdf, key, title):
    item = {
        "lib_key": f"u/{key}", "item_key": key, "title": title,
        "file_name": pdf.name, "path": str(pdf),
    }
    api(base, "/api/zotero/open", item)
    encoded = quote(item["lib_key"], safe="")
    api(base, f"/api/zotero/doc/{encoded}", {
        "pages": 1, "page_sizes": [[612, 792]],
        "sentences": [
            {"p": 1, "t": "A study of water temperature.",
             "r": [[0.10, 0.10, 0.46, 0.04]], "z": "这是一项关于[[水温|water temperature]]的研究。"},
            {"p": 1, "t": "The results were consistent.",
             "r": [[0.10, 0.16, 0.44, 0.04]], "z": "实验结果一致。"},
        ],
        "paragraphs": [{"p": 1, "k": "body", "a": 0, "b": 2}],
    })
    return item


def native_dialog(pid):
    if os.name != "nt":
        return None
    import ctypes
    from ctypes import wintypes
    ui = ctypes.WinDLL("user32", use_last_error=True)
    callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    ui.EnumWindows.argtypes = [callback_type, wintypes.LPARAM]
    ui.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    ui.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    ui.IsWindowVisible.argtypes = [wintypes.HWND]
    windows = []

    @callback_type
    def visit(hwnd, _):
        owner = wintypes.DWORD()
        ui.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid and ui.IsWindowVisible(hwnd):
            name = ctypes.create_unicode_buffer(64)
            ui.GetClassNameW(hwnd, name, len(name))
            if name.value == "#32770":
                windows.append(hwnd)
        return 1

    ui.EnumWindows(visit, 0)
    return windows[0] if windows else None


def cancel_dialog(hwnd):
    import ctypes
    from ctypes import wintypes
    ui = ctypes.WinDLL("user32", use_last_error=True)
    ui.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    ui.PostMessageW(hwnd, 0x0010, 0, 0)


@contextmanager
def browser_page(pw, base, port, native):
    if native:
        endpoint = f"http://127.0.0.1:{port}"
        opener = build_opener(ProxyHandler({}))
        try:
            eventually(lambda: opener.open(endpoint + "/json/list", timeout=1).read(), seconds=12)
        except AssertionError as error:
            raise NativeDebugUnavailable from error
        browser = pw.chromium.connect_over_cdp(endpoint, timeout=15000)
        page = browser.contexts[0].pages[0]
        page.set_viewport_size({"width": 980, "height": 638})
        engine = "WebView2"
    elif os.name == "nt":
        browser = pw.chromium.launch(channel="msedge")
        page = browser.new_page(viewport={"width": 980, "height": 638})
        page.add_init_script('document.addEventListener("DOMContentLoaded", () => document.documentElement.dataset.platform = "windows")')
        engine = "Edge"
    else:
        engine = "WebKit"
        browser = pw.webkit.launch()
        page = browser.new_page(viewport={"width": 980, "height": 638})
        page.add_init_script("document.addEventListener('DOMContentLoaded', () => document.documentElement.dataset.windowControls = 'left')")
    page.route("**/api/service/check", lambda route: route.fulfill(json={"connected": True, "current": True}))
    try:
        page.goto(base)
        yield page, engine
    finally:
        browser.close()


def wait_reader(page, title):
    try:
        expect(page.locator("#zotero-doc-title")).to_have_text(title, timeout=15000)
        page.locator("#zotero-reader-body").wait_for(timeout=15000)
    except Exception as error:
        status = page.locator("#zotero-reader-status").text_content()
        raise AssertionError(f"Reader did not open {title}: {status}") from error
    assert page.locator("#zotero-doc-title").inner_text() == title


def reader_report(page, base, item, output, regression):
    api(base, "/api/zotero/open", item)
    wait_reader(page, item["title"])
    page.locator(".z-pdf-page canvas").first.wait_for()
    measured = []
    for width, height in [(980, 638), (920, 620), (1280, 800)]:
        page.set_viewport_size({"width": width, "height": height})
        page.wait_for_function("""() => {
            const pane = document.querySelector('#zotero-pane-left');
            const pdf = document.querySelector('.z-pdf-page');
            return pdf && Math.abs(pane.clientWidth - pdf.getBoundingClientRect().width) <= 1;
        }""")
        measured.append(page.locator("#zotero-pane-left").evaluate("(e) => ({client: e.clientWidth, horizontal: e.scrollWidth})"))
    page.locator("#zotero-margin-toggle").click()
    slider = page.locator("#zotero-translation-margin")
    assert slider.input_value() == "33"
    slider.press("End")
    assert slider.input_value() == "70"
    eventually(lambda: api(base, "/api/zotero/reader-layout")["translation_margin"] == 70)
    slider.press("Escape")
    page.locator("#zotero-zoom-in").click()
    assert page.locator("#zotero-zoom-label").inner_text() != "100%"
    page.keyboard.press(("Control" if os.name == "nt" else "Meta") + "+0")
    assert page.locator("#zotero-zoom-label").inner_text() == "100%"
    page.keyboard.press(("Control" if os.name == "nt" else "Meta") + "+f")
    page.locator("#zotero-search-input").wait_for()
    page.keyboard.press("Escape")
    page.locator("#zotero-zh-stream .z-sent").nth(1).click()
    page.locator("#zotero-focus-bar").wait_for()
    page.locator("#zotero-focus-meta").click()
    dock = page.locator("#zotero-focus-bar").get_attribute("data-dock")
    assert dock in ("left", "bottom", "right")
    eventually(lambda: api(base, "/api/zotero/reader-layout")["annotation_dock"] == dock)
    page.locator("#zotero-focus-clear").click()
    page.locator("#zotero-focus-bar").wait_for(state="hidden")
    page.locator("#zotero-mode-text").click()
    page.locator("#zotero-en-stream .z-sent").first.wait_for()
    page.locator("#zotero-mode-zh").click()
    assert page.locator("#zotero-pane-left").is_hidden()
    page.locator("#zotero-mode-pdf").click()
    if regression:
        split = page.locator("#zotero-splitter")
        before = page.locator("#zotero-pane-left").evaluate("(e) => e.clientWidth")
        split.press("ArrowRight")
        assert page.locator("#zotero-pane-left").evaluate("(e) => e.clientWidth") > before
        split.press("ArrowLeft")
        page.locator("#zotero-zoom-in").click()
        page.locator("#zotero-zoom-label").press("Space")
        assert page.locator("#zotero-zoom-label").inner_text() == "100%"
    page.locator("#zotero-margin-toggle").click()
    page.locator("#zotero-margin-reset").click()
    slider.press("Escape")
    page.screenshot(path=output / "reader.png", animations="disabled")
    return {"fit_width": measured, "margin_range": [4, 70], "annotation_dock": dock}


def reader_regressions(page, base, pdf, item):
    page.locator("#zotero-more-btn").click()
    page.locator("#zotero-font-inc").click()
    page.locator("#zotero-font-toggle").click()
    page.locator("#zotero-term-toggle").click()
    page.locator("#zotero-more-btn").click()
    page.set_viewport_size({"width": 920, "height": 620})
    page.wait_for_function("""() => {
        const pane = document.querySelector("#zotero-pane-left");
        return Math.abs(pane.clientWidth - pane.querySelector(".z-pdf-page").offsetWidth) <= 1;
    }""")
    page.locator("#zotero-pane-left").evaluate('(pane) => pane.scrollTo({ top: 100, behavior: "instant" })')
    def layout_saved():
        layout = api(base, "/api/zotero/reader-layout")
        return (
            layout["font_size"] == 17.5 and layout["serif"] and not layout["show_terms"]
            and any(position["lib_key"] == item["lib_key"] and position["left"] > 0
                    for position in layout["reading_positions"])
        )

    eventually(layout_saved, seconds=10)

    held = []
    second = seed(base, pdf, "FIXTURE02", "Latest synthetic paper")
    wait_reader(page, second["title"])
    page.route("**/api/zotero/doc/*FIXTURE01", lambda route: held.append(route), times=1)
    api(base, "/api/zotero/open", item)
    deadline = time.monotonic() + 8
    while not held and time.monotonic() < deadline:
        page.wait_for_timeout(100)
    assert held, "The older paper request was not intercepted"
    api(base, "/api/zotero/open", second)
    wait_reader(page, second["title"])
    held[0].continue_()
    page.wait_for_timeout(500)
    wait_reader(page, second["title"])


def native_export_report(app, env, pdf, output, regression):
    from pywinauto import Desktop, keyboard
    from zotero_ui_test import visible_control

    with running(app, env, native=True) as (pid, base):
        item = seed(base, pdf, "EXPORT01", "Native export fixture")
        api(base, "/api/zotero/open", item)
        more = eventually(lambda: visible_control(pid, "更多 ▾", "Button"), seconds=20)
        more.click_input()
        glossary = eventually(lambda: visible_control(pid, "术语表", "Button"), seconds=10)
        glossary.click_input()
        link = eventually(lambda: visible_control(pid, "导出 JSON", "Hyperlink"), seconds=10)
        link.click_input()
        try:
            hwnd = eventually(lambda: native_dialog(pid), seconds=4)
        except AssertionError:
            assert not regression, "The Windows app did not show a Save As dialog"
            return False
        window = Desktop(backend="uia").window(handle=hwnd)
        window.capture_as_image().save(output / "save-dialog.png")
        if not regression:
            cancel_dialog(hwnd)
            return True
        target = (Path(env["HERMENEUEIN_DATA"]) / "fixture glossary.json").resolve()
        edits = window.descendants(control_type="Edit")
        assert edits, "The Windows Save As dialog has no file name control"
        filename = next((edit for edit in edits if edit.element_info.automation_id == "1001"), edits[0])
        filename.click_input()
        keyboard.send_keys("^a")
        keyboard.send_keys(f'"{target}"', with_spaces=True)
        window.capture_as_image().save(output / "save-dialog-destination.png")
        keyboard.send_keys("{ENTER}")
        try:
            eventually(target.is_file, seconds=12)
        except AssertionError as error:
            if native_dialog(pid):
                window.capture_as_image().save(output / "save-dialog-after-submit.png")
            matches = [file.name for file in target.parent.glob("*glossary*")]
            raise AssertionError(f"Export destination files: {matches}") from error
        terms = json.loads(target.read_text(encoding="utf-8"))
        assert "water temperature" in json.dumps(terms), terms
        return True


class NativeDebugUnavailable(Exception):
    pass


def run(app, output, native, regression):
    with tempfile.TemporaryDirectory(prefix="pdft-parity-", ignore_cleanup_errors=True) as tmp:
        fixture = Path(tmp).resolve()
        data = fixture / "translated-fixture"
        data.mkdir()
        pdf = fixture / "合成论文.pdf"
        write_pdf(pdf)
        port = free_port()
        env = {**os.environ, "HERMENEUEIN_DATA": str(data), "HERMENEUEIN_NO_OPEN": "1",
               "HOME": str(fixture), "NO_PROXY": "127.0.0.1,localhost",
               "no_proxy": "127.0.0.1,localhost", "WEBVIEW2_USER_DATA_FOLDER": str(fixture / "webview"),
               "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS": f"--remote-debugging-port={port}"}
        with running(app, env, native) as (pid, base), sync_playwright() as pw, browser_page(pw, base, port, native) as (page, engine):
            page.locator("#pick-files").wait_for()
            page.screenshot(path=output / "workbench.png", animations="disabled")
            page.locator("#settings-tab").click()
            page.screenshot(path=output / "settings.png", animations="disabled")
            page.locator("#workspace-tab").click()
            with page.expect_file_chooser() as chooser:
                page.locator("#pick-files").click()
            chooser.value.set_files(pdf)
            page.get_by_text(pdf.name, exact=True).first.wait_for()
            item = seed(base, pdf, "FIXTURE01", "Synthetic paper")
            report = reader_report(page, base, item, output, regression)
            report["engine"] = engine
            if regression:
                reader_regressions(page, base, pdf, item)
                report["reader_preferences_saved"] = True
                report["latest_handoff_kept"] = True
        if regression:
            # A fresh loopback port proves the state came from app data rather than browser storage.
            with running(app, env, native=False) as (_, restarted):
                layout = api(restarted, "/api/zotero/reader-layout")
                assert layout["font_size"] == 17.5 and layout["serif"] and not layout["show_terms"]
                assert any(pos["lib_key"] == item["lib_key"] and pos["left"] > 0
                           for pos in layout["reading_positions"])
                with sync_playwright() as pw, browser_page(pw, restarted, port, native=False) as (page, _):
                    api(restarted, "/api/zotero/open", item)
                    wait_reader(page, item["title"])
                    page.wait_for_function('() => document.querySelector("#zotero-pane-left").scrollTop > 0')
                    assert page.locator("#zotero-zh-stream").evaluate('(stream) => stream.classList.contains("serif")')
        if os.name == "nt":
            report["native_save_dialog"] = native_export_report(app, env, pdf, output, regression)
        print(json.dumps(report, ensure_ascii=False))



if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("app", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--regression", action="store_true")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    try:
        run(args.app.resolve(), args.output.resolve(), native=os.name == "nt", regression=args.regression)
    except NativeDebugUnavailable:
        print("WebView2 DevTools port unavailable on this runner. Checking the shared UI in Edge.")
        run(args.app.resolve(), args.output.resolve(), native=False, regression=args.regression)
