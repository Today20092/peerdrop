# Installs the `peerdrop` command from the newest release, on Windows (x86_64):
#
#     irm https://github.com/Today20092/peerdrop/releases/latest/download/install.ps1 | iex
#
# PEERDROP_INSTALL_DIR: where to put it, instead of ~\.local\bin
# PEERDROP_VERSION: another version, such as 0.1.0
# PEERDROP_FROM: a folder of archives as a URL, for tests; needs PEERDROP_VERSION
& {
    $ErrorActionPreference = 'Stop'
    $repo = 'https://github.com/Today20092/peerdrop'
    $into = if ($env:PEERDROP_INSTALL_DIR) { $env:PEERDROP_INSTALL_DIR } else { Join-Path $HOME '.local\bin' }

    # Windows PowerShell 5.1 has `curl` as another command; curl.exe comes with Windows 10 and later.
    function Get-Url {
        $out = & curl.exe -fsSL @args
        if ($LASTEXITCODE) { throw "install.ps1: the download failed: $($args[-1])" }
        $out
    }

    $version = $env:PEERDROP_VERSION
    if (-not $version) {
        $version = (Get-Url -I -o NUL -w '%{url_effective}' "$repo/releases/latest") -replace '.*/v', ''
    }
    $name = "peerdrop-$version-x86_64-pc-windows-msvc"
    $from = if ($env:PEERDROP_FROM) { $env:PEERDROP_FROM } else { "$repo/releases/download/v$version" }

    $room = Join-Path ([IO.Path]::GetTempPath()) "peerdrop-$([guid]::NewGuid())"
    New-Item -ItemType Directory $room | Out-Null
    try {
        $zip = Join-Path $room "$name.zip"
        Get-Url -o $zip "$from/$name.zip"
        Get-Url -o "$zip.sha256" "$from/$name.zip.sha256"
        $sum = (Get-Content "$zip.sha256" -Raw).Split(' ')[0]
        if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne $sum) {
            throw 'install.ps1: the archive does not match its checksum'
        }
        Expand-Archive $zip $room
        New-Item -ItemType Directory -Force $into | Out-Null
        Copy-Item -Force (Join-Path $room "$name\peerdrop.exe") $into
    } finally {
        Remove-Item -Recurse -Force $room
    }
    Write-Output "Installed peerdrop ${version}: $(Join-Path $into 'peerdrop.exe')"
    if (($env:Path -split ';') -notcontains $into) {
        Write-Output "That folder is not on your PATH. For this shell: `$env:Path = `"$into;`$env:Path`""
    }
}
