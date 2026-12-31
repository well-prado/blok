# Installs blokctl on Windows from the GitHub releases and checks its SHA-256 before installing.
#
#   irm https://raw.githubusercontent.com/well-prado/blok/main/install.ps1 | iex
#
# $env:BLOK_VERSION = "v3.0.0-beta.49" pins a release; $env:BLOK_INSTALL_DIR sets the folder
# (default %USERPROFILE%\.local\bin), which is added to your PATH.
& {
	$ErrorActionPreference = "Stop"
	# Windows PowerShell 5.1: a progress bar makes a download many times slower, and TLS 1.2 is not always on.
	$ProgressPreference = "SilentlyContinue"
	[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

	$repo = "well-prado/blok"
	# Windows on ARM runs the x64 binary.
	$asset = "blokctl-x86_64-pc-windows-msvc"
	$dir = if ($env:BLOK_INSTALL_DIR) { $env:BLOK_INSTALL_DIR } else { Join-Path $env:USERPROFILE ".local\bin" }

	if ($env:BLOK_VERSION) {
		$url = "https://github.com/$repo/releases/download/$env:BLOK_VERSION/$asset.exe"
	} else {
		try {
			$releases = Invoke-RestMethod "https://api.github.com/repos/$repo/releases?per_page=30"
		} catch {
			throw "blok install: could not list the releases (GitHub API rate limit?); set `$env:BLOK_VERSION, e.g. `"v3.0.0-beta.49`". $_"
		}
		# The newest release that ships this binary, betas included, as install.sh does.
		$url = $releases | ForEach-Object { $_.assets } | Where-Object { $_.name -eq "$asset.exe" } |
			Select-Object -First 1 -ExpandProperty browser_download_url
		if (-not $url) { throw "blok install: no release ships $asset.exe yet" }
	}

	$tmp = Join-Path ([IO.Path]::GetTempPath()) ("blok-" + [Guid]::NewGuid())
	New-Item -ItemType Directory $tmp | Out-Null
	try {
		Write-Host "Downloading $url"
		Invoke-WebRequest $url -OutFile "$tmp\blokctl.exe" -UseBasicParsing
		Invoke-WebRequest ($url -replace "\.exe$", ".sha256") -OutFile "$tmp\blokctl.sha256" -UseBasicParsing
		$want = ((Get-Content "$tmp\blokctl.sha256" -Raw).Trim() -split "\s+")[0]
		$got = (Get-FileHash "$tmp\blokctl.exe" -Algorithm SHA256).Hash
		if (-not $want -or $got -ne $want) {
			throw "blok install: SHA-256 mismatch for $asset (expected $want, got $got); nothing was installed"
		}
		New-Item -ItemType Directory -Force $dir | Out-Null
		Move-Item -Force "$tmp\blokctl.exe" "$dir\blokctl.exe"
	} finally {
		Remove-Item -Recurse -Force $tmp
	}

	$version = & "$dir\blokctl.exe" --version
	if ($LASTEXITCODE -ne 0) { throw "blok install: installed $dir\blokctl.exe, but it does not run on this system" }
	Write-Host "Installed $version at $dir\blokctl.exe"

	$mine = [Environment]::GetEnvironmentVariable("Path", "User")
	if (($mine -split ";") -notcontains $dir) {
		[Environment]::SetEnvironmentVariable("Path", (@($dir, $mine) | Where-Object { $_ }) -join ";", "User")
		Write-Host "Added $dir to your PATH; other terminals see it once reopened"
	}
	if (($env:Path -split ";") -notcontains $dir) { $env:Path = "$dir;$env:Path" }
}
