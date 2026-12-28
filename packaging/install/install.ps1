# Wrapt installer for Windows (per-user, no administrator rights needed).
#
#   irm <release base>/install.ps1 | iex
#
# Downloads the desktop installer for this computer and the release's SHA256SUMS, verifies the
# checksum (a mismatch installs nothing), runs the installer silently and opens the app. A release
# without a Windows app (none is released until it is signed) installs nothing and names the way that
# works on Windows today: the server inside WSL 2.
#
# Environment (optional):
#   WRAPT_INSTALL_BASE_URL   where the installer and SHA256SUMS are downloaded from
#
# Dot-sourcing this file defines the functions without running them (the tests do that).

$ErrorActionPreference = 'Stop'

$DefaultBaseUrl = 'https://github.com/wrapt-sh/wrapt/releases/latest/download'

# What a person on Windows can do without the app.
$WslAdvice = @(
    'You can run a Wrapt server on Windows inside WSL 2 with Docker and use it in the browser. In a WSL terminal run:'
    "  curl -fsSL $DefaultBaseUrl/install.sh | sh -s -- --cli"
    'The guide: https://github.com/wrapt-sh/wrapt/blob/main/docs/self-hosting.md'
) -join "`n"

# Downloads one file. The tests replace this function with a fake.
function Invoke-Download {
    param([string]$Url, [string]$OutFile)
    Invoke-WebRequest -Uri $Url -OutFile $OutFile -UseBasicParsing
}

# Runs the per-user installer silently. The tests replace this function with a fake.
function Start-WraptSetup {
    param([string]$Path)
    $p = Start-Process -FilePath $Path -ArgumentList '/S' -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "installing failed (exit code $($p.ExitCode))" }
}

# Opens the installed app. The tests replace this function with a fake.
function Open-WraptApp {
    # The Cargo binary is wrapt-desktop and the Tauri config renames nothing; Wrapt.exe is a fallback.
    foreach ($name in 'wrapt-desktop.exe', 'Wrapt.exe') {
        $exe = Join-Path $env:LOCALAPPDATA "Wrapt\$name"
        if (Test-Path $exe) { Start-Process -FilePath $exe; return }
    }
}

function Get-FileSha256 {
    param([string]$Path)
    return (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLowerInvariant()
}

# Installs Wrapt. Throws one message per refusal. Returns after printing one line on success.
function Install-Wrapt {
    param(
        [string]$BaseUrl = $(if ($env:WRAPT_INSTALL_BASE_URL) { $env:WRAPT_INSTALL_BASE_URL } else { $DefaultBaseUrl }),
        [string]$Arch = $env:PROCESSOR_ARCHITECTURE
    )

    if ($Arch -ne 'AMD64') {
        throw "this computer's architecture ($Arch) is not supported.`n$WslAdvice"
    }
    $target = 'x86_64-pc-windows-msvc'

    $work = Join-Path ([System.IO.Path]::GetTempPath()) ("wrapt-install-" + [System.Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $sumsPath = Join-Path $work 'SHA256SUMS'
        try { Invoke-Download -Url "$BaseUrl/SHA256SUMS" -OutFile $sumsPath }
        catch { throw "download failed: $BaseUrl/SHA256SUMS" }
        if (-not (Test-Path $sumsPath)) { throw "download failed: $BaseUrl/SHA256SUMS" }

        # The installer's file name carries the version: wrapt-desktop-<version>-<target>.exe.
        $pattern = '^wrapt-desktop-.*-' + [regex]::Escape($target) + '\.exe$'
        $expected = $null
        $bundle = $null
        foreach ($line in Get-Content $sumsPath) {
            $parts = $line -split '\s+', 2
            if ($parts.Count -lt 2) { continue }
            $name = $parts[1].TrimStart('*').Trim()
            if ($name -match $pattern) { $bundle = $name; $expected = $parts[0].ToLowerInvariant() }
        }
        if (-not $bundle) {
            throw "there is no Windows app yet: it is released once it is signed. Nothing was installed.`n$WslAdvice"
        }

        $bundlePath = Join-Path $work $bundle
        try { Invoke-Download -Url "$BaseUrl/$bundle" -OutFile $bundlePath }
        catch { throw "download failed: $BaseUrl/$bundle" }
        if (-not (Test-Path $bundlePath)) { throw "download failed: $BaseUrl/$bundle" }

        $actual = Get-FileSha256 -Path $bundlePath
        if ($actual -ne $expected) {
            Remove-Item -Force $bundlePath
            throw "checksum mismatch for $bundle; nothing was installed"
        }

        Start-WraptSetup -Path $bundlePath
        Open-WraptApp
        Write-Output 'Wrapt is installed. Open it from the Start menu to get started.'
    }
    finally {
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
}

if ($MyInvocation.InvocationName -ne '.') {
    try { Install-Wrapt }
    catch {
        [Console]::Error.WriteLine("wrapt install: $($_.Exception.Message)")
        # Only a script file has a path. With `irm ... | iex` an exit would close the person's window
        # before they can read the line above.
        if ($MyInvocation.MyCommand.Path) { exit 1 }
    }
}
