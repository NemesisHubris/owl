# Install Owl from this repository's GitHub releases (Windows, PowerShell).
#
#   irm https://raw.githubusercontent.com/NemesisHubris/owl/main/install.ps1 | iex
#
# It installs the newest release, a beta included. Not tested on Windows yet.
#
#   $env:OWL_VERSION       release to install, e.g. 0.6.2-beta.1 (default: the newest)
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
        # The newest release, a pre-release too (GitHub's "latest" skips them).
        $base = "https://github.com/$repo/releases/latest/download"
        try {
            $newest = @(Invoke-RestMethod "https://api.github.com/repos/$repo/releases?per_page=1")[0].tag_name
            if ($newest -match '^v\d') { $base = "https://github.com/$repo/releases/download/$newest" }
        } catch { }
    }
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        try {
            Invoke-WebRequest "$base/$file" -OutFile (Join-Path $tmp $file) -UseBasicParsing
        } catch {
            Write-Host "Couldn't download Owl from $base."
            Write-Host "Check https://github.com/$repo/releases, or build it from source (see the README)."
            return
        }
        Invoke-WebRequest "$base/$file.sha256" -OutFile (Join-Path $tmp "$file.sha256") -UseBasicParsing
        $want = ((Get-Content (Join-Path $tmp "$file.sha256")) -split '\s+')[0].ToLower()
        $got = (Get-FileHash (Join-Path $tmp $file) -Algorithm SHA256).Hash.ToLower()
        if ($want -ne $got) { throw 'The checksum does not match, so nothing was installed.' }
        Expand-Archive (Join-Path $tmp $file) -DestinationPath $tmp -Force
        $dir = if ($env:OWL_INSTALL_DIR) { $env:OWL_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\owl' }
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
        # A running owl.exe can be renamed but not overwritten, so a reinstall moves it aside first.
        $target = Join-Path $dir 'owl.exe'
        if (Test-Path $target) {
            Remove-Item "$target.old" -Force -ErrorAction SilentlyContinue
            Rename-Item $target "$target.old" -Force
        }
        Copy-Item (Join-Path $tmp 'owl.exe') $target -Force
        Write-Host "Installed owl to $dir\owl.exe"
        if (($env:PATH -split ';') -notcontains $dir) { Write-Host "Add $dir to your PATH to run it." }
    } finally {
        Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Install-Owl
