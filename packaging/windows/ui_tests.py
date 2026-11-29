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

from playwright.sync_api import sync_playwright

from smoke import api, eventually, write_pdf


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


@contextmanager
def running(app, env, native):
    args = [str(app)] if native else [str(app), "--browser"]
    process = subprocess.Popen(args, env=env)
    try:
        def endpoint():
            if process.poll() is not None:
                raise AssertionError(f"Desktop exited with {process.returncode}")
            bridge = json.loads((Path(env["HERMENEUEIN_DATA"]) / "bridge.json").read_bytes())
            if bridge["pid"] == process.pid and api(bridge["url"], "/api/state"):
                return bridge["url"]
        yield process, eventually(endpoint)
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


def reader_report(page, base, item, output):
    api(base, "/api/zotero/open", item)
    page.locator("#zotero-reader-body").wait_for()
    page.locator(".z-pdf-page canvas").first.wait_for()
    title = page.locator("#zotero-doc-title").inner_text()
    assert title == item["title"], title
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
    page.wait_for_function("async () => (await (await fetch('/api/zotero/reader-layout')).json()).translation_margin === 70")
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
    page.wait_for_function("async (dock) => (await (await fetch('/api/zotero/reader-layout')).json()).annotation_dock === dock", arg=dock)
    page.locator("#zotero-focus-clear").click()
    page.locator("#zotero-focus-bar").wait_for(state="hidden")
    page.locator("#zotero-mode-text").click()
    page.locator("#zotero-en-stream .z-sent").first.wait_for()
    page.locator("#zotero-mode-zh").click()
    assert page.locator("#zotero-pane-left").is_hidden()
    page.locator("#zotero-mode-pdf").click()
    page.locator("#zotero-margin-toggle").click()
    page.locator("#zotero-margin-reset").click()
    slider.press("Escape")
    page.screenshot(path=output / "reader.png", animations="disabled")
    return {"fit_width": measured, "margin_range": [4, 70], "annotation_dock": dock}


class NativeDebugUnavailable(Exception):
    pass


def run(app, output, native):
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
        with running(app, env, native) as (process, base), sync_playwright() as pw, browser_page(pw, base, port, native) as (page, engine):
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
            report = reader_report(page, base, item, output)
            report["engine"] = engine
            if engine == "WebView2":
                page.locator("#zotero-more-btn").click()
                page.locator("#zotero-glossary-toggle").click()
                export = page.locator("#zotero-glossary-export")
                export.wait_for()
                export.click(no_wait_after=True)
                try:
                    dialog = eventually(lambda: native_dialog(process.pid), seconds=4)
                except AssertionError:
                    dialog = None
                report["native_save_dialog"] = bool(dialog)
                if dialog:
                    cancel_dialog(dialog)
            print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("app", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    try:
        run(args.app.resolve(), args.output.resolve(), native=os.name == "nt")
    except NativeDebugUnavailable:
        print("WebView2 DevTools port unavailable on this runner. Checking the shared UI in Edge.")
        run(args.app.resolve(), args.output.resolve(), native=False)
