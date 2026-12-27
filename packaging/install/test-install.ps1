# Offline tests of install.ps1 with a fake downloader (run with `pwsh packaging/install/test-install.ps1`).
# Nothing is installed: the setup and app-open steps are replaced by fakes.
$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
. (Join-Path $here 'install.ps1')

$script:failures = 0
$script:served = @{}        # file name -> content served by the fake downloader
$script:setupRan = $false
$script:opened = $false
$script:downloads = @()

function Invoke-Download {
    param([string]$Url, [string]$OutFile)
    $name = $Url.Substring($Url.LastIndexOf('/') + 1)
    $script:downloads += $name
    if (-not $script:served.ContainsKey($name)) { throw "404 $Url" }
    [System.IO.File]::WriteAllText($OutFile, $script:served[$name])
}
function Start-WraptSetup { param([string]$Path) $script:setupRan = $true }
function Open-WraptApp { $script:opened = $true }

function Sha256Of([string]$text) {
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($text)
    $hash = [System.Security.Cryptography.SHA256]::Create().ComputeHash($bytes)
    return (($hash | ForEach-Object { $_.ToString('x2') }) -join '')
}

$bundleName = 'wrapt-desktop-1.2.3-x86_64-pc-windows-msvc.exe'
$content = 'fixture installer'

function Reset-Fakes([string]$sums, [bool]$withBundle, [string]$bundleContent) {
    $script:served = @{}
    if ($sums) { $script:served['SHA256SUMS'] = $sums }
    if ($withBundle) { $script:served[$bundleName] = $bundleContent }
    $script:setupRan = $false
    $script:opened = $false
    $script:downloads = @()
}

function Check([string]$name, [bool]$ok) {
    if ($ok) { Write-Host "ok   $name" } else { Write-Host "FAIL $name"; $script:failures++ }
}

function Try-Install([string]$arch) {
    try {
        $out = Install-Wrapt -BaseUrl 'https://downloads.example/wrapt' -Arch $arch
        return @{ ok = $true; message = ($out -join "`n") }
    } catch {
        return @{ ok = $false; message = $_.Exception.Message }
    }
}

$goodSums = "$(Sha256Of $content)  $bundleName`n"

# Success.
Reset-Fakes $goodSums $true $content
$r = Try-Install 'AMD64'
Check 'success installs and opens the app' ($r.ok -and $script:setupRan -and $script:opened)
Check 'success prints one line' ($r.message -match 'Wrapt is installed')

# Checksum mismatch: refused, the installer never runs.
Reset-Fakes $goodSums $true 'tampered installer'
$r = Try-Install 'AMD64'
Check 'a checksum mismatch is refused' ((-not $r.ok) -and $r.message -match 'checksum mismatch')
Check 'a checksum mismatch installs nothing' ((-not $script:setupRan) -and (-not $script:opened))

# Download failure: no checksum file, then a checksum file without the installer.
Reset-Fakes $null $false ''
$r = Try-Install 'AMD64'
Check 'a missing SHA256SUMS is a download failure' ((-not $r.ok) -and $r.message -match 'download failed' -and -not $script:setupRan)
Reset-Fakes $goodSums $false ''
$r = Try-Install 'AMD64'
Check 'a missing installer is a download failure' ((-not $r.ok) -and $r.message -match 'download failed' -and -not $script:setupRan)

# Unsupported architecture: nothing is downloaded.
Reset-Fakes $goodSums $true $content
$r = Try-Install 'ARM64'
Check 'an unsupported architecture is refused' ((-not $r.ok) -and $r.message -match 'not supported' -and $script:downloads.Count -eq 0)

# No internal names in the text.
$text = Get-Content (Join-Path $here 'install.ps1') -Raw
Check 'no internal names in the installer text' ($text -notmatch 'OV\d|ADR-\d')

if ($script:failures -gt 0) {
    Write-Host "$($script:failures) failure(s)"
    exit 1
}
Write-Host 'all installer tests passed'
