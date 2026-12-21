$ErrorActionPreference = "Stop"

$Repo = "lostf1sh/agents"
$Version = if ($env:AGENTS_VERSION) { $env:AGENTS_VERSION } else { "latest" }
$InstallDir = if ($env:AGENTS_INSTALL_DIR) { $env:AGENTS_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "agents\bin" }

$Archive = "agents-x86_64-pc-windows-msvc.zip"
if ($Version -eq "latest") {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $Clean = $Version.TrimStart("v")
    $BaseUrl = "https://github.com/$Repo/releases/download/v$Clean"
}

$Tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("agents-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $Tmp | Out-Null

try {
    $ZipPath = Join-Path $Tmp $Archive
    $ShaPath = Join-Path $Tmp "$Archive.sha256"

    Write-Host "Downloading $Archive..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ZipPath -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/$Archive.sha256" -OutFile $ShaPath -UseBasicParsing

    $Expected = (Get-Content $ShaPath -Raw).Trim().Split()[0].ToLower()
    $Actual = (Get-FileHash $ZipPath -Algorithm SHA256).Hash.ToLower()
    if ($Expected -ne $Actual) {
        throw "Checksum mismatch! expected=$Expected actual=$Actual"
    }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Expand-Archive -Path $ZipPath -DestinationPath $InstallDir -Force

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not ($UserPath -split ";" | Where-Object { $_ -eq $InstallDir })) {
        $NewPath = if ([string]::IsNullOrWhiteSpace($UserPath)) { $InstallDir } else { "$UserPath;$InstallDir" }
        [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
        Write-Host "Added $InstallDir to your user PATH (restart your terminal to pick it up)."
    }

    $Bin = Join-Path $InstallDir "agents.exe"
    Write-Host "Installed agents to $Bin"
    & $Bin --version
} finally {
    Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
}
