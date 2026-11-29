[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('build', 'test')][string] $Command,
    [switch] $Release
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$target = 'x86_64-pc-windows-msvc'
$project = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$manifest = Join-Path $project 'Cargo.toml'
$metadata = cargo metadata --format-version 1 --manifest-path $manifest --locked --filter-platform $target |
    ConvertFrom-Json
$zlib = $metadata.packages | Where-Object name -eq 'libz-sys' | Select-Object -First 1
$headers = (Join-Path (Split-Path $zlib.manifest_path) 'src/zlib').Replace('\', '/')
if (-not (Test-Path (Join-Path $headers 'zlib.h'))) {
    throw 'The locked libz-sys crate does not contain the expected zlib headers.'
}

# FreeType's bundled build points libpng to an unpackaged Git submodule.
# Reuse the headers from the same locked libz-sys crate that provides z.lib.
$oldFlags = $env:CFLAGS_x86_64_pc_windows_msvc
$oldEscaping = $env:CC_SHELL_ESCAPED_FLAGS
$oldVcpkg = $env:ZLIB_NO_VCPKG
try {
    $env:CC_SHELL_ESCAPED_FLAGS = '1'
    $env:ZLIB_NO_VCPKG = '1'
    $env:CFLAGS_x86_64_pc_windows_msvc = ('{0} -I"{1}"' -f $oldFlags, $headers).Trim()
    $flags = @('--manifest-path', $manifest, '--locked', '--target', $target)
    if ($Release) { $flags += '--release' }
    cargo $Command @flags
} finally {
    $env:CFLAGS_x86_64_pc_windows_msvc = $oldFlags
    $env:CC_SHELL_ESCAPED_FLAGS = $oldEscaping
    $env:ZLIB_NO_VCPKG = $oldVcpkg
}
