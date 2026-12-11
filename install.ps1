# Install Owl from this repository's GitHub releases (Windows, PowerShell).
#
#   irm https://raw.githubusercontent.com/NemesisHubris/owl/main/install.ps1 | iex
#
# There is no release yet (Owl is beta and changing every day), so until the first one is
# published this script stops and says so. Not tested on Windows yet.
#
#   $env:OWL_VERSION       release to install, e.g. 0.7.0 (default: the latest)
#   $env:OWL_INSTALL_DIR   where to put owl.exe (default: %LOCALAPPDATA%\Programs\owl)

$ErrorActionPreference = 'Stop'
$repo = 'NemesisHubris/owl'

function Install-Owl {
    if (-not [Environment]::Is64BitOperatingSystem) { throw 'Owl has no 32-bit Windows build.' }
    $arm = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq [System.Runtime.InteropServices.Architecture]::Arm64
    $target = if ($arm) { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
    $file = "owl-$target.zip"
    if ($env:OWL_VERSION) {
        $base = "https://github.com/$repo/releases/download/v$($env:OWL_VERSION.TrimStart('v'))"
    } else {
        $base = "https://github.com/$repo/releases/latest/download"
    }
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        try {
            Invoke-WebRequest "$base/$file" -OutFile (Join-Path $tmp $file) -UseBasicParsing
        } catch {
            Write-Host 'There is no Owl release to install yet.'
            Write-Host 'Owl is beta and in very active development; releases will appear at'
            Write-Host "https://github.com/$repo/releases. Until then, build it from source (see the README)."
            return
        }
        Invoke-WebRequest "$base/$file.sha256" -OutFile (Join-Path $tmp "$file.sha256") -UseBasicParsing
        $want = ((Get-Content (Join-Path $tmp "$file.sha256")) -split '\s+')[0].ToLower()
        $got = (Get-FileHash (Join-Path $tmp $file) -Algorithm SHA256).Hash.ToLower()
        if ($want -ne $got) { throw 'The checksum does not match, so nothing was installed.' }
        Expand-Archive (Join-Path $tmp $file) -DestinationPath $tmp -Force
        $dir = if ($env:OWL_INSTALL_DIR) { $env:OWL_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\owl' }
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
        Copy-Item (Join-Path $tmp 'owl.exe') (Join-Path $dir 'owl.exe') -Force
        Write-Host "Installed owl to $dir\owl.exe"
        if (($env:PATH -split ';') -notcontains $dir) { Write-Host "Add $dir to your PATH to run it." }
    } finally {
        Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Install-Owl
