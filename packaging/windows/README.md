# Windows 11 x64 preview

The [Windows CI workflow](../../.github/workflows/windows-x64.yml) produces a per-user setup EXE, the Zotero XPI and SHA-256 checksums. The installer uses Microsoft Edge WebView2 Evergreen. It bundles the CPU layout model and fonts.

## Build

On Windows x64, install Rust stable, Visual Studio C++ Build Tools with the Windows SDK, PowerShell 7 and Inno Setup 6. From the project root, run:

```powershell
./packaging/windows/cargo.ps1 test
./packaging/windows/build.ps1 -Output dist/windows-x64
```

Setup installs to `%LOCALAPPDATA%\Programs\PDF Translator`. The application stores API keys, reading preferences and translation data under `%LOCALAPPDATA%\Hermeneuein`.

## Zotero

In PDF Translator, select **Zotero → 一键接入**. If multiple profiles are registered, select the intended profile in Zotero settings. If Zotero asks you to enable the plugin, use **Tools → Plugins**. The included XPI can also be installed from that menu.

The Zotero item context menu, PDF reader toolbar and **Ctrl+Alt+T** launch PDF Translator with the selected PDF. CI exercises cold and warm starts using simulated bridge requests. Before a public Windows release, verify those three entry points on Windows 11 with Zotero 10, including startup with a minimized PDF Translator window.
