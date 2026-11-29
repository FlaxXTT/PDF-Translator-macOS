[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $Output,
    [string] $RuntimeArchive,
    [string] $InnoSetup = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$ProgressPreference = 'SilentlyContinue'

if (-not $IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'The Windows package must be built on Windows x64 with the MSVC toolchain.'
}
$project = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$outputDir = (New-Item -ItemType Directory -Force -Path $Output).FullName
$work = Join-Path ([IO.Path]::GetTempPath()) ('pdf-translator-build-' + [Guid]::NewGuid())
$stage = Join-Path $work 'app'
$resources = Join-Path $stage 'Resources'
$sources = @{
    mac = @{
        Url = 'https://github.com/FlaxXTT/PDF-Translator-macOS/releases/download/v2.10.2-macos.28/PDF-Translator-2.10.2-build28-macos-arm64.zip'
        Hash = 'fac5f9c2869db202e4b5d38749997eab68f381b7026a2e9c6fb88d23b8d93229'
    }
    onnx = @{
        Url = 'https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.32.0/microsoft.ml.onnxruntime.1.32.0.nupkg'
        Hash = 'a9150bc2992cbbb6722070da9910e1ffa989a8bfc67bdd5bb8e745ca755641db'
    }
    pdfium = @{
        Url = 'https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F8111/pdfium-win-x64.tgz'
        Hash = '3452d11031050ec65e57f180215b57b9e6d465e3fbedafa8a77ad90885c7d23e'
    }
}

function Confirm-Hash([string] $File, [string] $Expected) {
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $File).Hash -ne $Expected) {
        throw "Invalid SHA-256 for $File"
    }
}

function Get-VerifiedArchive([string] $Key, [string] $Name) {
    $file = Join-Path $work $Name
    Invoke-WebRequest $sources[$Key].Url -OutFile $file -MaximumRetryCount 3
    Confirm-Hash $file $sources[$Key].Hash
    return $file
}

function Copy-ZipEntry($Archive, [string] $Name, [string] $Destination) {
    $entry = $Archive.GetEntry($Name)
    if ($null -eq $entry) { throw "Missing asset $Name" }
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Destination) | Out-Null
    [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $Destination)
}

Push-Location $project
try {
    New-Item -ItemType Directory -Force -Path $resources | Out-Null
    $macAssets = if ($RuntimeArchive) {
        (Resolve-Path -LiteralPath $RuntimeArchive).Path
    } else {
        Get-VerifiedArchive 'mac' 'macos-build28.zip'
    }
    Confirm-Hash $macAssets $sources.mac.Hash
    $zip = [IO.Compression.ZipFile]::OpenRead($macAssets)
    try {
        foreach ($line in (Get-Content 'packaging/runtime-assets.sha256')) {
            $hash, $asset = $line -split '\s+', 2
            if ($asset -like '*.dylib') { continue }
            if ($asset -notmatch '^(models|fonts)/[a-zA-Z0-9_.-]+$') { throw "Unexpected runtime asset: $asset" }
            $destination = Join-Path $resources $asset
            Copy-ZipEntry $zip "PDF Translator.app/Contents/Resources/$asset" $destination
            Confirm-Hash $destination $hash
        }
    } finally { $zip.Dispose() }

    Copy-Item -Recurse 'web' $resources
    Copy-Item -Recurse 'upstream-notices' (Join-Path $resources 'licenses')
    Copy-Item 'LICENSE' (Join-Path $resources 'licenses/LICENSE')
    $onnx = Get-VerifiedArchive 'onnx' 'onnxruntime.nupkg'
    $zip = [IO.Compression.ZipFile]::OpenRead($onnx)
    try {
        foreach ($dll in @('onnxruntime.dll', 'onnxruntime_providers_shared.dll')) {
            Copy-ZipEntry $zip "runtimes/win-x64/native/$dll" (Join-Path $resources "models/$dll")
        }
        Copy-ZipEntry $zip 'LICENSE' (Join-Path $resources 'licenses/ONNX-Runtime-Windows/LICENSE')
        Copy-ZipEntry $zip 'ThirdPartyNotices.txt' (Join-Path $resources 'licenses/ONNX-Runtime-Windows/ThirdPartyNotices.txt')
    } finally { $zip.Dispose() }

    $pdfium = Get-VerifiedArchive 'pdfium' 'pdfium.tgz'
    $pdfiumDir = (New-Item -ItemType Directory (Join-Path $work 'pdfium')).FullName
    tar -xzf $pdfium -C $pdfiumDir
    Copy-Item (Join-Path $pdfiumDir 'bin/pdfium.dll') (Join-Path $resources 'models/pdfium.dll')
    Copy-Item -Recurse (Join-Path $pdfiumDir 'licenses') (Join-Path $resources 'licenses/PDFium')

    # App-local C++ runtime keeps setup non-admin and supports clean Windows installations.
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $vs) { throw 'Install the MSVC x64 C++ build tools.' }
    $redist = Get-ChildItem -Directory (Join-Path $vs 'VC/Redist/MSVC') |
        Where-Object Name -Match '^\d+(\.\d+)+$' | Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Get-ChildItem -Directory (Join-Path $_.FullName 'x64') -Filter 'Microsoft.VC*.CRT' -ErrorAction SilentlyContinue } |
        Select-Object -First 1
    if (-not $redist) { throw 'The licensed MSVC x64 redistributable files are missing.' }
    Copy-Item (Join-Path $redist.FullName '*.dll') $stage
    # ONNX/PDFium also load from the executable directory when resolving their own dependencies.
    $bootstrapper = Join-Path $stage 'MicrosoftEdgeWebview2Setup.exe'
    Invoke-WebRequest 'https://go.microsoft.com/fwlink/p/?LinkId=2124703' -OutFile $bootstrapper -MaximumRetryCount 3
    $signature = Get-AuthenticodeSignature $bootstrapper
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
        throw 'The Evergreen WebView2 bootstrapper did not pass signature validation.'
    }

    & (Join-Path $PSScriptRoot "cargo.ps1") build -Release
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $project 'target' }
    $app = Join-Path $stage 'PDF Translator.exe'
    Copy-Item (Join-Path $target 'x86_64-pc-windows-msvc/release/hermeneuein.exe') $app
    $xpi = Join-Path $resources 'pdf-translator-zotero.xpi'
    $export = Start-Process -FilePath $app -ArgumentList ('--export-zotero-plugin "{0}"' -f $xpi) -Wait -PassThru
    if ($export.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $xpi)) { throw 'Could not export the embedded Zotero XPI.' }

    & $InnoSetup "/DStage=$stage" "/DOutput=$outputDir" (Join-Path $PSScriptRoot 'setup.iss')
    $installer = Join-Path $outputDir 'PDF-Translator-2.10.2-build29-windows-x64-setup.exe'
    if ((Get-Item -LiteralPath $installer).Length -gt 270MB) {
        throw 'The Windows installer exceeds the 270 MiB size budget.'
    }
    Copy-Item $xpi (Join-Path $outputDir 'pdf-translator-zotero.xpi')
    $sums = foreach ($file in @($installer, (Join-Path $outputDir 'pdf-translator-zotero.xpi'))) {
        '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant(), (Split-Path -Leaf $file)
    }
    Set-Content -Encoding ascii -Path (Join-Path $outputDir 'SHA256SUMS.txt') -Value $sums
    Write-Output $installer
} finally {
    Pop-Location
    Remove-Item -Recurse -Force -LiteralPath $work -ErrorAction SilentlyContinue
}
